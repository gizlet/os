# Gizlet OS

[简体中文](README.zh-CN.md) · [Install Gizlet OS](https://gizlet.io/install) · [Browse Store](https://gizlet.io/explore) · [Build a Gizlet](https://gizlet.io/create)

**TL;DR** — Gizlet OS turns budget RK3326 handhelds (R36S, R36MAX2, G80C, R36S V20) into pocket Linux computers with a 60 FPS gamepad-first Launcher, an open Store, signed OTA updates, and a clean three-layer architecture (**`rootfs`** → **`runtime`** → **`game / app` & `service`**).

---

## Screenshots

<p align="center">
  <img src="docs/screenshots/launcher-home.png" width="48%" alt="Gizlet Launcher Home 3D carousel with favorites and dock">&nbsp;
  <img src="docs/screenshots/launcher-games.png" width="48%" alt="Games 3D cartridge carousel">
  <br><sub>Home 3D carousel and Games shelf</sub>
</p>

<p align="center">
  <img src="docs/screenshots/launcher-apps.png" width="48%" alt="Apps 3D cartridge carousel">&nbsp;
  <img src="docs/screenshots/launcher-now-playing.png" width="48%" alt="Now Playing page for background audio">
  <br><sub>Apps shelf and Background Audio (Now Playing)</sub>
</p>

<p align="center">
  <img src="docs/screenshots/rustcraft.png" width="48%" alt="Rustcraft 3D voxel survival sandbox running on Gizlet OS">&nbsp;
  <img src="docs/screenshots/overeaten.png" width="48%" alt="Overeaten 3D sushi buffet game">
  <br><sub>Native 3D games in Rust + raylib: <a href="https://github.com/gizlet/rustcraft">Rustcraft</a> and <a href="https://github.com/gizlet/overeaten">Overeaten</a></sub>
</p>

<p align="center">
  <img src="docs/screenshots/bud-office.png" width="48%" alt="Bud Office monitoring Codex and Claude Code sessions">&nbsp;
  <img src="docs/screenshots/gizlet-live.png" width="48%" alt="Gizlet Live TV and radio built with Flutter">
  <br><sub>Native apps: <a href="https://github.com/gizlet/bud-office">Bud Office</a> (Rust + raylib) and <a href="https://github.com/gizlet/live">Gizlet Live</a> (Flutter + GStreamer)</sub>
</p>

<details>
<summary>More screenshots: Services, Settings, Wi-Fi, Remote Connection, Display &amp; Screen Cast, Power, Controls &amp; Apps</summary>

<p align="center">
  <img src="docs/screenshots/launcher-services.png" width="48%" alt="Services carousel showing Tailscale running">&nbsp;
  <img src="docs/screenshots/launcher-settings.png" width="48%" alt="Grouped Settings menu">
  <br><sub>Background Services and Settings</sub>
</p>

<p align="center">
  <img src="docs/screenshots/launcher-wifi.png" width="48%" alt="Wi-Fi settings">&nbsp;
  <img src="docs/screenshots/launcher-wifi-join.png" width="48%" alt="Gamepad on-screen keyboard for Wi-Fi password">
  <br><sub>Wi-Fi networks and gamepad on-screen keyboard</sub>
</p>

<p align="center">
  <img src="docs/screenshots/launcher-remote.png" width="48%" alt="Remote Connection with account-authenticated Wi-Fi Access and SSH">&nbsp;
  <img src="docs/screenshots/launcher-display.png" width="48%" alt="Display settings with brightness, Dark/Light theme, and Screen Cast">
  <br><sub>Remote Connection (Wi-Fi Access &amp; SSH) and Display / Screen Cast</sub>
</p>

<p align="center">
  <img src="docs/screenshots/launcher-battery.png" width="48%" alt="Battery status and sleep timers">&nbsp;
  <img src="docs/screenshots/launcher-power.png" width="48%" alt="Power menu with Sleep, Restart, and Power Off">
  <br><sub>Battery settings and Power menu</sub>
</p>

<p align="center">
  <img src="docs/screenshots/launcher-button-test.png" width="48%" alt="Controller button and stick test">&nbsp;
  <img src="docs/screenshots/little-prince.png" width="48%" alt="The Little Prince 3D adventure">
  <br><sub>Button Test and <a href="https://github.com/li3g/little-prince">The Little Prince</a></sub>
</p>

<p align="center">
  <img src="docs/screenshots/emulation-center.png" width="48%" alt="Emulation Center showing RetroArch, PPSSPP, and TF2 games folder">
  <br><sub><a href="https://github.com/gizlet/emulation-center">Emulation Center</a></sub>
</p>

<sub>Launcher captures use the R36S 4:3 layout with simulated hardware and service states.</sub>
</details>

---

## Architecture: Three Layers

Gizlet OS splits the system into **three decoupled layers** so hardware updates never break software, shared engines are never duplicated across packages, and user data always survives updates:

```text
Layer 3 │ Games, Apps & Services        (.gzl packages in /data/device/packages/)
        │ ├── Games & Apps  (kind="app")      Full-screen · per-profile saves · optional bg audio
        │ └── Services      (kind="service")  systemd daemons · auto-rollback · gamepad settings UI
        ▼
Layer 2 │ Shared Runtimes               (read-only SquashFS in /data/device/runtime/)
        │ ├── Extension Runtimes  (kind="runtime", Schema 3)
        │ │   runtime-bunjs · runtime-pm · runtime-frt · runtime-retroarch · runtime-ppsspp · runtime-flycast · ...
        │ └── System Runtime 1    (/data/device/runtime/1.sqfs)
        │     Debian forky arm64 · glibc · Mesa (Panfrost/PanVK) · SDL2 · raylib 6.0 & 6.2 · GStreamer · Gizlet Sans
        ▼
Layer 1 │ Read-Only rootfs & Boot       (TF1 FAT16 + read-only SquashFS)
        │ U-Boot multi-board probe · Linux kernel + Wi-Fi/BT/USB-NIC drivers · Debian trixie + systemd
```

1. **Layer 1 — `rootfs` (Read-only OS base)**
   One TF1 image covers the R36 board family: U-Boot probes the board and display at boot, then boots a read-only Debian `trixie` arm64 root with `systemd`, pinned Wi-Fi/Bluetooth/USB-Ethernet drivers, the boot splash, power management, audio routing, and the system UI overlay. User data lives separately on `/data`, split into shared `/data/device/` and per-profile `/data/profiles/<id>/`.
2. **Layer 2 — `runtime` (Shared read-only SquashFS runtimes)**
   - **System Runtime 1 (`1.sqfs`)** is the board-independent arm64 userland ABI that the Launcher and apps run against via `gizlet-run`. Because it is completely separate from `rootfs` (self-contained Debian `forky` `glibc`, Mesa Panfrost/PanVK Vulkan, SDL2, raylib 6.0 & 6.2, GStreamer, OpenSSL 3, PipeWire ALSA client plugins, PDFium, and Gizlet Sans fonts), signed OTA updates upgrade graphics, codecs, and fonts without reflashing your card. [Runtime details](runtime/README.md)
   - **Extension Runtimes (`kind = "runtime"`, Schema 3)** extend Runtime 1 with modular, read-only `runtime.sqfs` layers for engines, emulators, and language VMs (such as Bun JS/TS, PortMaster, Godot, RetroArch, Java, or Python) without duplicating `libc6`, Mesa, ALSA, or SDL2.
3. **Layer 3 — `game / app` & `service` (Installable `.gzl` packages)**
   Everything users install from the Store (or sideload via `.gzl`) lives under `/data/device/packages/` and runs as its own unprivileged per-package user, while every local profile keeps its own saves, favorites, home folder, and service state under `/run/gizlet/profile` — preserved across updates and uninstalls.

---

## Build for Gizlet OS

Every Gizlet package — game, app, service, or runtime — is described by one [`gizlet.toml`](https://github.com/gizlet/gizlet/blob/main/docs/gizlet-toml.md) at the project root and packed into a `.gzl` (a ZIP containing `manifest.json`, `CHECKSUMS`, and your files).

- **Fastest start (with an AI coding agent):** point your agent at [`gizlet/skill`](https://github.com/gizlet/skill) — it scaffolds the repo, builds for handheld/desktop/web, checks Store rules, and publishes for you.
- **Two ways to publish:** upload straight from your computer with only a Gizlet account ([`gizlet.io/create`](https://gizlet.io/create), no GitHub required), or publish from GitHub Releases with [`gizlet/.github`](https://github.com/gizlet/.github#releasing-to-gizlet-store).

### 1. Build a Game (`kind = "app"`, `category = "game"`)

- **Recommended stack:** **Rust + raylib (6.2 or 6.0)** + [`gizlet/device-input`](https://github.com/gizlet/device-input) (links Runtime 1's DRM/GLES3 `libraylib.so` for 60 FPS 2D & 3D on Mali-G31), or **C/C++ + SDL2 / OpenGL ES 3.0 / Vulkan** against Runtime 1.
- **Multi-platform in one `gizlet.toml`:** add `aarch64-unknown-linux-gnu` (`lite`) for handhelds, plus optional `wasm32-unknown-emscripten` (instant browser play on `gizlet.io`) and macOS/Windows packages.
- **Environment provided at launch:** `GIZLET_SAVE_DIR` (per-profile saves), [`GIZLET_SHARED_DIR`](launcher/README.md#background-downloads) (public content across profiles), `GIZLET_LANG` (`en` / `zh-CN`), `GIZLET_SWAP_AB`, and `GIZLET_FONT_DIR` (shared Gizlet Sans + Phosphor Icons).

```toml
id = "io.example.rocket-snail"
name = "Rocket Snail"
version = "0.1.0"
category = "game"
runtime = 1
icon = "store/icon.png"

[[packages]]
target = "aarch64-unknown-linux-gnu"
tier = "lite"
entry = "bin/rocket-snail"
```

Examples: [Overeaten](https://github.com/gizlet/overeaten) · [Rustcraft](https://github.com/gizlet/rustcraft) · [The Little Prince](https://github.com/li3g/little-prince) · [SuperTux](https://github.com/gizlet/supertux)

### 2. Build an App (`kind = "app"`, `category = "app"`)

- **Rust + [`gizlet/rayui`](https://github.com/gizlet/rayui):** lightweight, gamepad-first native UI sharing the Launcher's design tokens and Gizlet Sans fonts.
- **Flutter + [`gizlet/flutter_gizlet`](https://github.com/gizlet/flutter_gizlet):** full Flutter apps running directly on DRM/KMS via [`flutter-pi`](https://github.com/gizlet/flutter-pi) with hardware video playback and gamepad focus navigation.
- **OS capabilities ready out of the box:**
  - **Background audio:** add `background = ["audio"]` and report a media session (`rayui::media`, `gizlet_app.h`, or `GizletMediaSession`) so players can press **FN → Go Home and Keep Playing**. [Background audio](launcher/README.md#background-audio)
  - **Built-in AI gateway:** call `http://127.0.0.1:8766/v1` with any OpenAI SDK (chat, speech, voices, transcription) — no API keys inside your app. [AI gateway](launcher/README.md#ai-for-apps)
  - **Driverless printing & power control:** print PDFs via `gizlet print submit` and request screen-off/awake leases on `/run/gizlet/power.sock`.

Examples: [Bud Office](https://github.com/gizlet/bud-office) · [Models Viewer](https://github.com/gizlet/models-viewer) · [Gizlet Live](https://github.com/gizlet/live) · [Browser](https://github.com/gizlet/browser) · [rayui Gallery](https://github.com/gizlet/rayui-gallery)

### 3. Build a Service (`kind = "service"`)

Services are background daemons managed by `systemd` per profile — they keep running while games take the screen and across Launcher restarts.

- Keep the daemon in the foreground; stdout/stderr goes to `gizlet service logs <id>`.
- Persist configuration in `GIZLET_STATE_DIR` (survives updates and uninstalls) and sockets in `GIZLET_RUNTIME_DIR`.
- **Mandatory `settings` UI:** every service must ship a full-screen gamepad settings program (`settings = "bin/..."`) opened from **Services**, so users can sign in and configure it right on the handheld without SSH.
- **Automatic rollback:** if an updated service crashes or exits within 3 seconds of starting, Gizlet OS restores the previous version automatically.
- **Minimal privileges:** declare only needed capabilities from `CAP_NET_ADMIN`, `CAP_NET_BIND_SERVICE`, or `CAP_NET_RAW`.

```toml
id = "io.example.my-daemon"
name = "My Daemon"
version = "0.1.0"
kind = "service"
runtime = 1

[[packages]]
target = "aarch64-unknown-linux-gnu"
tier = "lite"
entry = "bin/my-daemon"
settings = "bin/my-daemon-settings"
capabilities = ["CAP_NET_ADMIN"]
```

Example: [Tailscale](https://github.com/gizlet/tailscale) · [Service contract](launcher/README.md#services)

### 4. Build a Runtime (`kind = "runtime"`, Schema 3)

Want to write games or apps in **Java**, Python, Godot, LÖVE2D, or another language/engine without bundling a 100 MB runtime into every single app? Package the runtime **once** as a shared read-only SquashFS layer at Layer 2.

Take **`runtime-java`** as an example:

1. **Build a slim `runtime.sqfs` on top of Runtime 1.** Package the arm64 JRE plus a small runner (`bin/java-run`) into a read-only SquashFS image. Align with Runtime 1's Debian `forky` arm64 ABI and **never duplicate** `libc6`, Mesa, ALSA, or SDL2 — reuse `GIZLET_RUNTIME_1` (`/data/device/runtime/1`).
2. **Publish it as `kind = "runtime"` (manifest schema 3).** Runtime packages are automatically kept out of Store browsing lists and resolved transparently as transitive dependencies when an app installs or updates.

```toml
# github.com/you/runtime-java — gizlet.toml
id = "io.example.runtime-java"
name = "Java Runtime"
version = "0.1.0"
kind = "runtime"
runtime = 1

[[packages]]
target = "aarch64-unknown-linux-gnu"
tier = "lite"
entry = "bin/java-run"
rootfs = "runtime.sqfs"
```

3. **Keep every Java app tiny.** Any game or app just ships its `.jar` and assets and points `runner` at your runtime (or lists additional engine layers in `runtimes`, with optional `args` and a SquashFS `payload`):

```toml
# github.com/you/my-java-app — gizlet.toml
id = "io.example.my-java-app"
name = "My Java App"
version = "0.1.0"
category = "app"
runtime = 1

[[packages]]
target = "aarch64-unknown-linux-gnu"
tier = "lite"
runner = "github.com/you/runtime-java"
entry = "app.jar"
args = ["-Xmx256m"]
```

> **At runtime:** Gizlet OS installs shared runtimes once under `/data/device/packages/runtimes/`, loop-mounts the runner, its `runtimes`, and optional `payload` read-only under `/run/gizlet/mnt/`, invokes `<runner.entry> run --dir=... --entry=... --save=... [-- <args...>]` as the app's unprivileged user (with `GIZLET_RUNTIME_1`, `GIZLET_RUNNER_ROOT`, `GIZLET_PAYLOAD_ROOT`, and `GIZLET_RUNTIMES_JSON`), and automatically garbage-collects unreferenced runtimes on uninstall. Official examples: [`runtime-bunjs`](https://github.com/gizlet/runtime-bunjs), [`runtime-pm`](https://github.com/gizlet/runtime-pm), [`runtime-frt`](https://github.com/gizlet/runtime-frt), [`runtime-retroarch`](https://github.com/gizlet/runtime-retroarch), and [`runtime-ppsspp`](https://github.com/gizlet/runtime-ppsspp) · [`gizlet.toml` Schema 3 spec](https://github.com/gizlet/gizlet/blob/main/docs/gizlet-toml.md#kinds).

---

## System Highlights

- **Gamepad-first 3D Launcher** — 60 FPS Home, Games, Apps, and Services carousels, Dark/Light themes, English & Chinese UI, and customizable A/B layout.
- **FN System Menu & Background Audio** — Press **FN** over any running app to adjust volume/brightness, control Now Playing, send audio apps to the background, or quit back cleanly. [System menu](launcher/README.md#system-menu)
- **Store & Desktop Card Management** — Install from [gizlet.io](https://gizlet.io) directly on the handheld (no account needed, Stable or Dev channels), or manage apps offline on a Mac/PC with the [Gizlet desktop app](https://gizlet.io/install).
- **Wi-Fi Access & SSH** — Signed in to your Gizlet account, manage files, apps, logs, and updates over Wi-Fi from your desktop Launcher (HTTPS) or browser, with SSH available alongside it. [Remote Connection](launcher/README.md#remote-connection)
- **Connectivity & Media** — Wi-Fi with on-screen keyboard, Bluetooth speakers & headphones (PipeWire + WirePlumber with FastStream / aptX LL / aptX / SBC-XQ / SBC / LC3) / gamepads / BLE remotes, USB Audio & Ethernet, AirPlay 2 / DLNA Screen Cast, and driverless IPP/AirPrint printing.
- **Profiles & Kids Mode** — Separate local profiles with independent saves, favorites, and home folders; optional parent-PIN Kids Mode with an allowlisted Launcher.
- **Signed OTA Updates with Rollback** — Runtime and Launcher updates download in the background, verify signatures, and automatically restore the previous pair if the new Launcher fails to boot.

---

## Supported Handhelds & Install

Gizlet OS builds per-SoC microSD card images that share the same rootfs, Runtime 1 (`1.sqfs`), Launcher, and Store:

- **Rockchip RK3326** (`gizlet-os-rk3326.img.gz`, auto-detects board & panel): **R36S** (original dual-RAM incl. R36S-V12 Panel 0 & V30 NV3051D), **R36MAX2** (1024×768), **R36S V12 Clone** (8 GB eMMC), **G80C / G80CA**, **R36S V20**. [RK3326 guide](soc/rockchip/rk3326/README.md)
- **Rockchip RK3566** (`gizlet-os-rk3566.img.gz`, Mali-G52 MP2 / Panfrost, manual board selection): **Anbernic RG353V / RG353VS / RG353M / RG353P / RG353PS** (boots from TF1 without modifying internal eMMC). [RK3566 guide](soc/rockchip/rk3566/README.md)
- **Allwinner H700** (`gizlet-os-h700.img.gz`, Mali-G31 MP2 / Panfrost): **Anbernic RG35XX Plus / 2024 / H / SP / Pro**, **RG40XX H / V**, **RG34XX / SP**, **RG28XX**, **RG CubeXX**. [H700 guide](soc/allwinner/h700/README.md)
- **Allwinner A133 / A133P** (`gizlet-os-a133.img.gz`, PowerVR GE8300 via mainline `drm/imagination` + Mesa Vulkan / Zink): **TRIMUI Brick Pro** (boots from TF slot without modifying internal eMMC). [A133 guide](soc/allwinner/a133/README.md)

Use the **[Gizlet desktop app](https://gizlet.io/install)** (macOS / Windows) to flash a fresh microSD card or update an existing card while keeping `/data`. Always keep your stock TF1 as a backup. See the [RK3326 SoC guide](soc/rockchip/rk3326/README.md) for hardware probing, TF2/eMMC mounts, and local flashing (`flash.sh` / `flash.ps1`).

---

## Repository Layout

| Path | Role |
| --- | --- |
| [`soc/`](soc/rockchip/rk3326/README.md) | Per-SoC U-Boot, kernel, board device trees, panel probing, and card layout |
| `rootfs/` | Locked Debian `trixie` arm64 base packages and system config |
| [`runtime/`](runtime/README.md) | System Runtime 1 (`1.sqfs`): Debian `forky` libs, Mesa, raylib, SDL2, GStreamer, JPEG 62 and 8, PNG, FreeType, OpenGL, OpenAL Soft, Gizlet Sans |
| [`launcher/`](launcher/README.md) | Rust + `rayui` handheld Launcher, `gizlet` CLI, Store, AI gateway, Wi-Fi Access, and System UI |
| `services/` | Boot splash (`splash`), power daemon (`power`), audio jack, session, and system UI units |
| `examples/` | Minimal example packages (e.g. `print-worksheet`) |
| `targets/` | SD card image assembly and QEMU / image / OTA / inbox test suites |
| [`third_party/`](third_party/README.md) | Pinned upstream sources (Linux, U-Boot, rkbin, firmware, `gizlet/rocknix`) and licenses |
| [`devops/`](devops/bazel/krun/README.md) | Bazel rules, `libkrun` build microVM, flashing and release scripts |

---

## Build from Source

Install **Bazel 9.3.3** on an Apple Silicon Mac (no other build tools needed; Bazel runs native Linux stages and image tests inside a hermetic `libkrun` microVM — see [Build VM](devops/bazel/krun/README.md)).

```sh
# Build the RK3326 / H700 / A133 card images
bazel build --config=rk3326 //targets/sd_image/soc/rockchip/rk3326:gizlet-os-rk3326
bazel build --config=h700   //targets/sd_image/soc/allwinner/h700:gizlet-os-h700
bazel build --config=a133   //targets/sd_image/soc/allwinner/a133:gizlet-os-a133

# Run every test CI and the releases run: image, rootfs, QEMU boot, OTA, print and
# inbox, the Launcher's unit tests, Runtime 1, the boot splash, power and scripts.
# On a Mac the C tests that run on the host are skipped under --config=rk3326;
# run them without it.
bazel test --config=rk3326 --test_output=errors --local_test_jobs=1 \
  //targets/sd_image/soc/rockchip/rk3326:release_tests
```

## CI, Releases & License

- **CI & Review:** Pull requests run command-gated `Bazel build and test (R36S)` and `Codex Code Review` via shared [Gizlet workflows](https://github.com/gizlet/.github).
- **Releases:** Pushing a `vMAJOR.MINOR.PATCH` tag publishes signed card images, Runtime 1 SquashFS, and the Launcher bundle to `gizlet.io` (stable channel); every push to `main` publishes a signed development Runtime + Launcher pair (`?channel=dev`).
- **License:** Original code in this repository is licensed under the [Apache License 2.0](LICENSE). Third-party system components retain their upstream licenses; see [third_party/README.md](third_party/README.md).
