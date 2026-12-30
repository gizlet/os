# Gizlet OS

[简体中文](README.zh-CN.md) · [Install Gizlet OS](https://gizlet.io/install) · [Browse Store](https://gizlet.io/explore) · [Build a Gizlet](https://gizlet.io/create) · [Contributing](CONTRIBUTING.md)

**TL;DR** — Gizlet OS turns affordable ARM64 retro handhelds (**Rockchip RK3326 / RK3566**, **Allwinner H700 / A133P** — R36S family, Anbernic RG351 / RG353 / RGXX, Powkiddy RGB20S / RGB10X, TRIMUI Brick Pro) into pocket Linux computers with a 60 FPS gamepad-first Launcher, an open Store, a built-in **My ROMs** multi-card manager, a unified virtual Xbox 360 gamepad bus, plug-and-play exFAT TF1 storage, signed **whole-system A/B OTA updates**, and a clean three-layer architecture (**`rootfs`** → **`runtime`** → **`game / app` & `service`**).

---

## Screenshots

<p align="center">
  <img src="docs/screenshots/launcher-home.png" width="48%" alt="My Pocket 3D coverflow shelf with L/R top-bar navigation and L2/R2 subview tabs">&nbsp;
  <img src="docs/screenshots/launcher-store.png" width="48%" alt="Gizlet Store 16:9 Featured 3D coverflow and curated sections">
  <br><sub>My Pocket 3D shelf and Store 16:9 Featured coverflow</sub>
</p>

<p align="center">
  <img src="docs/screenshots/launcher-roms.png" width="48%" alt="My ROMs split-pane multi-card manager with L2/R2 platform filters and ready ROM grid">&nbsp;
  <img src="docs/screenshots/launcher-fn-drawer.png" width="48%" alt="Fn frosted quick-settings drawer with 4x4 controls and brightness/volume sliders">
  <br><sub>Built-in My ROMs manager and Fn frosted quick-settings drawer</sub>
</p>

<p align="center">
  <img src="docs/screenshots/rustcraft.png" width="48%" alt="Rustcraft 3D voxel survival sandbox running on Gizlet OS">&nbsp;
  <img src="docs/screenshots/elements.png" width="48%" alt="Elements 3D fluid spirit adventure built by the Gizlet community">
  <br><sub>Native 3D games in Rust + raylib: <a href="https://github.com/gizlet/rustcraft">Rustcraft</a> and <a href="https://github.com/sid9017/element">Elements</a> (community open-source)</sub>
</p>

<p align="center">
  <img src="docs/screenshots/fishon.png" width="48%" alt="Fishon pixel-art dual-stick fishing game from the community">&nbsp;
  <img src="docs/screenshots/libretv.png" width="48%" alt="LibreTV community pocket video hub with local, cloud, and AirPlay playback">
  <br><sub>Community open-source game &amp; app: <a href="https://github.com/sid9017/fishon">Fishon</a> and <a href="https://github.com/kidd365/gizlet-libretv">LibreTV (影盒)</a></sub>
</p>

<details>
<summary>More screenshots: Dark theme, First-Boot Welcome, Multilingual Search, Now Playing, Performance &amp; Clocks, Sound &amp; AirPlay Audio, Unified Controllers, Runtimes, Services, Display/Cast, USB/Remote, Wi-Fi, Hardware Diagnostics &amp; Community Apps</summary>

<p align="center">
  <img src="docs/screenshots/launcher-home-dark.png" width="48%" alt="My Pocket 3D shelf in Dark theme">&nbsp;
  <img src="docs/screenshots/launcher-welcome.png" width="48%" alt="First-boot 3D Cover Flow language picker and setup wizard">
  <br><sub>Dark theme My Pocket and First-Boot 3D Cover Flow language picker</sub>
</p>

<p align="center">
  <img src="docs/screenshots/launcher-list-search.png" width="48%" alt="Zero-icon dense list with right-side live multilingual search drawer">&nbsp;
  <img src="docs/screenshots/launcher-now-playing.png" width="48%" alt="Now Playing page for background audio with source chips and queue">
  <br><sub>Dense list with offline multilingual search and Background Audio (Now Playing)</sub>
</p>

<p align="center">
  <img src="docs/screenshots/launcher-performance.png" width="48%" alt="Performance settings with CPU/GPU/RAM clocks, ZRAM, Graphics Driver, and Speaker Tuning">&nbsp;
  <img src="docs/screenshots/launcher-settings.png" width="48%" alt="Sound settings with Bluetooth aptX LL codec, single-row volume slider, and AirPlay Audio">
  <br><sub>Performance (clocks, ZRAM, G31 driver, Speaker Tuning) and Sound / AirPlay Audio</sub>
</p>

<p align="center">
  <img src="docs/screenshots/launcher-controls.png" width="48%" alt="Controls settings showing Swap A/B, Controller Rumble, and unified virtual Xbox 360 controllers">&nbsp;
  <img src="docs/screenshots/launcher-runtimes.png" width="48%" alt="Settings Runtimes manager for shared Schema 3 SquashFS runtimes">
  <br><sub>Unified Virtual Controllers (inputd) and Shared Runtimes Manager</sub>
</p>

<p align="center">
  <img src="docs/screenshots/launcher-services.png" width="48%" alt="Settings Services page for background services and system services">&nbsp;
  <img src="docs/screenshots/launcher-display.png" width="48%" alt="Display settings with brightness, Dark/Light theme, and Screen Cast">
  <br><sub>Background / System Services and Display / Screen Cast</sub>
</p>

<p align="center">
  <img src="docs/screenshots/launcher-remote.png" width="48%" alt="Remote Connection with USB Computer Mode and account-authenticated Wi-Fi Access">&nbsp;
  <img src="docs/screenshots/launcher-wifi.png" width="48%" alt="Wi-Fi settings with per-network IP configuration and Power Save">
  <br><sub>USB Computer Mode / Remote Connection and Wi-Fi</sub>
</p>

<p align="center">
  <img src="docs/screenshots/launcher-diagnostics.png" width="48%" alt="Unified Hardware and Sleep Diagnostics with Automatic and Manual compatibility tests">&nbsp;
  <img src="docs/screenshots/launcher-button-test.png" width="48%" alt="Controller button, stick, rumble, and RGB LED test">
  <br><sub>Unified Hardware &amp; Sleep Diagnostics and Button / Rumble / RGB Test</sub>
</p>

<p align="center">
  <img src="docs/screenshots/cloudmusic.png" width="48%" alt="CloudWave community offline and cloud music player with synced lyrics">&nbsp;
  <img src="docs/screenshots/catcalendar.png" width="48%" alt="Cat Calendar community watercolor desk and Chinese Lunar almanac">
  <br><sub>Community open-source apps: <a href="https://github.com/kidd365/gizlet-cloudmusic">CloudWave (云音)</a> and <a href="https://github.com/sid9017/catcalendar">Cat Calendar (喵历)</a></sub>
</p>

<p align="center">
  <img src="docs/screenshots/forge-night-shift.png" width="48%" alt="Forge Night Shift community wave-survival foundry action game">&nbsp;
  <img src="docs/screenshots/pomodoro-pocket.png" width="48%" alt="Pocket Tomato community handheld Pomodoro focus timer">
  <br><sub>Community open-source: <a href="https://github.com/1056767249-sys/forge-night-shift">Forge Night Shift</a> and <a href="https://github.com/fboo/pomodoro-pocket">Pocket Tomato</a></sub>
</p>

<p align="center">
  <img src="docs/screenshots/bud-office.png" width="48%" alt="Bud Office monitoring Codex and Claude Code sessions">&nbsp;
  <img src="docs/screenshots/gizlet-live.png" width="48%" alt="Gizlet Live TV and radio built with Flutter">
  <br><sub>Native apps: <a href="https://github.com/gizlet/bud-office">Bud Office</a> (Rust + raylib) and <a href="https://github.com/gizlet/live">Gizlet Live</a> (Flutter + GStreamer)</sub>
</p>

<p align="center">
  <img src="docs/screenshots/little-prince.png" width="48%" alt="The Little Prince 3D adventure">&nbsp;
  <img src="docs/screenshots/audiofilus.png" width="48%" alt="Audiofilus pixel-art cassette music player with native background audio">
  <br><sub><a href="https://github.com/li3g/little-prince">The Little Prince</a> and <a href="https://github.com/gizlet/audiofilus">Audiofilus</a></sub>
</p>

<sub>Launcher captures use the 4:3 (640×480 HiDPI, 1280×960) layout with Gizlet Sans and simulated hardware/service states.</sub>
</details>

---

## Architecture: Three Layers & 4-Partition Storage

Gizlet OS splits the system into **three decoupled layers** so hardware updates never break software, shared engines are never duplicated across packages, and user data always survives updates:

```text
Layer 3 │ Games, Apps & Services
        │ ├── Games & Apps  (kind="app")      exFAT /media/tf1/apps/ (.gzl + .gzla) · ext4 per-profile saves & private HOME
        │ └── Services      (kind="service")  per-profile systemd daemons · auto-rollback · gamepad settings UI
        ▼
Layer 2 │ Shared Runtimes                     (read-only SquashFS in /var/lib/gizlet/)
        │ ├── Extension Runtimes  (kind="runtime", Schema 3)
        │ │   runtime-rag · runtime-ppsspp · runtime-flycast · runtime-gizbox · runtime-godot4 · runtime-love · runtime-bunjs · runtime-box64 · ...
        │ └── System Runtime 1    (/var/lib/gizlet/runtime/1.sqfs, content-addressed r1-<8hex>)
        │     Debian forky arm64 · glibc · Mesa 26.3.2 (Panfrost/PanVK/PowerVR+Zink) + optional G31 · SDL2 & SDL3 · raylib 6.0 & 6.2 · GStreamer · OpenAL · gptokeyb2 · Gizlet Sans
        ▼
Layer 1 │ Read-Only rootfs & A/B OS Boot      (TF1 4-partition: GIZLETBOOT · SquashFS rootfs · GIZLETVAR ext4 · GIZLETDATA exFAT)
        │ Per-SoC U-Boot · Linux 7.1.2 + embedded initramfs (A/B OTA b1-<8hex>) · Wi-Fi/BT/USB-NIC drivers · gizlet-inputd · Debian trixie + systemd + PipeWire/WirePlumber
```

1. **Layer 1 — `rootfs`, 4-Partition TF1 Storage & A/B OS Base**
   Four SoC families (RK3326, RK3566, H700, A133) share one read-only Debian `trixie` arm64 base with **Linux 7.1.2**, `systemd`, system-wide PipeWire + WirePlumber, pinned Wi-Fi/Bluetooth/USB-Ethernet drivers, the **`gizlet-inputd`** unified virtual Xbox 360 gamepad daemon, boot splash, early-boot low-battery guard & offline charging, power management, and hardware OSD overlay. Each TF1 card separates system state from user-accessible files:
   - **`GIZLETBOOT` (p1, FAT16):** U-Boot, dual A/B kernel/DTB banks (`Image` + `slot_a/dtbs` and `slot_b/`), `dtbs/selection.txt`, and optional `setup.ini` / `authorized_keys` / `freq.txt`.
   - **`rootfs` (p2, read-only SquashFS):** immutable factory OS base kept untouched as a clean fallback (and replaced directly on PC card updates).
   - **`GIZLETVAR` (p3, ext4 at `/var/lib/gizlet`, symlinked from `/data`):** per-profile saves and private app `HOME`s (`/var/lib/gizlet/profiles/<id>/`), shared runtimes, background services, Store & My ROMs metadata, and A/B OS `rootfs.sqfs` + OTA slots.
   - **`GIZLETDATA` (p4, exFAT at `/media/tf1`):** readable directly on Windows, macOS, and Linux — holds `apps/` (installed apps or drag-and-drop `.gzl`/`.gzla` packages that unpack automatically in the background on boot), `shared/` (cross-profile writable app data and `shared/launcher/` custom Launcher music/SFX), and your own folders for ROMs and local game files. Mounted globally read-only to apps, with each app bind-mounted read-write only to its own `/media/tf1/shared/<id>/`. Older 3-partition cards upgrade losslessly in-place under **Settings → Storage**.
2. **Layer 2 — `runtime` (Shared read-only SquashFS runtimes)**
   - **System Runtime 1 (`1.sqfs`)** is the board-independent arm64 userland ABI that the Launcher and apps run against via `gizlet-run`. It bundles self-contained Debian `forky` `glibc`, Mesa 26.3.2 (Panfrost, auto-enabled PanVK & PowerVR Vulkan without CPU Lavapipe fallback on hardware GPUs, Zink, llvmpipe), an isolated optional **`gizlet/g31`** Rust Mali-G31 driver under `drivers/g31/` (selectable per boot on RK3326/H700 with automatic Mesa failsafe rollback), slim **SDL2 2.32.10** and **SDL3 3.4.22** (both with opaque KMSDRM scanout FB patches), raylib 6.0 & 6.2, GStreamer (with Hantro VPU decode), OpenSSL 3, OpenGL, OpenAL Soft, PipeWire ALSA client plugins, `gptokeyb2`, PDFium, JPEG 62 & 8 / PNG / FreeType, `C.UTF-8` locale, and Gizlet Sans fonts. Its content-addressed `runtime-id` (`r1-<8hex>`) lets signed OTA updates skip downloading the Runtime whenever it has not changed. [Runtime details](runtime/README.md)
   - **Extension Runtimes (`kind = "runtime"`, Schema 3)** extend Runtime 1 with modular, read-only `runtime.sqfs` layers for emulators, engines, and language VMs ([`runtime-rag`](https://github.com/gizlet/runtime-rag) with 15 native retro 2D cores, [`runtime-ppsspp`](https://github.com/gizlet/runtime-ppsspp), [`runtime-flycast`](https://github.com/gizlet/runtime-flycast), [`runtime-gizbox`](https://github.com/gizlet/runtime-gizbox), [`runtime-godot4`](https://github.com/gizlet/runtime-godot4), [`runtime-love`](https://github.com/gizlet/runtime-love), GMLoader, Bun, Box64, Java, Python, Mono, Weston, …) without duplicating `libc6`, Mesa, ALSA, SDL2, or SDL3.
3. **Layer 3 — `game / app` & `service` (`.gzl` packages & `.gzla` asset packs)**
   Every installed package runs as its own unprivileged per-package UID (never root) with an isolated private `HOME=$GIZLET_SAVE_DIR/.home` (`0700`) and read-only/noexec `/home`, while each local profile keeps its own saves, recent play history, permissions, and service state under `/run/gizlet/profile` — preserved across updates and uninstalls.

---

## Build for Gizlet OS

Every Gizlet package — game, port, app, custom launcher, service, or runtime — is described by one [`gizlet.toml`](https://github.com/gizlet/gizlet/blob/main/docs/gizlet-toml.md) at the project root and packed into a `.gzl` (a ZIP containing `manifest.json`, `CHECKSUMS`, and your files, plus optional `.gzla` split asset packs).

- **Fastest start (with an AI coding agent):** point your agent at [`gizlet/skill`](https://github.com/gizlet/skill) — it scaffolds the repo, builds for handheld/desktop/web, checks Store rules, and publishes for you.
- **Two ways to publish:** upload straight from your computer with only a Gizlet account ([`gizlet.io/create`](https://gizlet.io/create), no GitHub required), or publish from GitHub Releases with [`gizlet/.github`](https://github.com/gizlet/.github#releasing-to-gizlet-store).

### 1. Build a Game or Port (`kind = "app"`, `category = "game"`)

- **Recommended native stack:** **Rust + raylib (6.2 or 6.0)** + [`gizlet/device-input`](https://github.com/gizlet/device-input) (links Runtime 1's DRM/GLES3 `libraylib.so` for 60 FPS 2D & 3D), or **C/C++ + SDL3 / SDL2 / OpenGL ES 3.0 / Vulkan** against Runtime 1.
- **Standard Xbox 360 input out of the box:** `gizlet-inputd` exposes built-in and external BT/USB controllers as canonical Linux `xpad` Xbox 360 virtual gamepads (`gizlet-vpad/slot0..3`, with rumble), so SDL2, SDL3, emulators, and ports work natively without custom `SDL_GAMECONTROLLERCONFIG` overrides; ports that need keyboard/mouse emulation can use Runtime 1's `gptokeyb2` and `GIZLET_UINPUT_SOCK`.
- **Ports, split assets & local game data (Schema 4 & 5):** set `platform = "port"` (or any of the 36 Store-synced retro platforms such as `nes`, `snes`, `gb`, `gba`, `md`, `psp`, `dc`, `psx`, `pico8`, …) and declare up to 8 [`[[assets]]`](https://github.com/gizlet/gizlet/blob/main/docs/gizlet-toml.md#shared-asset-packs) slots — either hosted `.gzla` asset packs / optional DLCs (up to 2 GiB each, shared across targets) or local user-supplied game data / ROM slots (`download = false` with declarative `[[assets.detect]]` rules, or `generic = true` descriptors for platform-wide ROM auto-discovery in **My ROMs**). Self-contained ports & homebrew appear in **Store** and **My Pocket**, while packages requiring local assets route cleanly to **My ROMs**.
- **Multi-platform in one `gizlet.toml`:** ship `aarch64-unknown-linux-gnu` (`lite`) for handhelds alongside optional `wasm32-unknown-emscripten` (instant browser play on `gizlet.io`) and macOS/Windows packages.
- **Environment provided at launch:** `GIZLET_APP_DIR` (read-only package files), `GIZLET_SAVE_DIR` (per-profile saves on ext4), private `HOME=$GIZLET_SAVE_DIR/.home`, [`GIZLET_SHARED_DIR`](launcher/README.md#background-downloads) (cross-profile writable data on exFAT `/media/tf1/shared/<id>/`), `GIZLET_LANG` (`en` / `zh-CN`), `GIZLET_SWAP_AB`, and `GIZLET_FONT_DIR` (shared Gizlet Sans + Phosphor Icons).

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

Examples: [Rustcraft](https://github.com/gizlet/rustcraft) · [Elements](https://github.com/sid9017/element) · [Fishon](https://github.com/sid9017/fishon) · [The Little Prince](https://github.com/li3g/little-prince) · [Forge Night Shift](https://github.com/1056767249-sys/forge-night-shift) · [Neon Rift V2](https://github.com/1056767249-sys/neon-rift-v2) · [Hop Relay](https://github.com/gizlet/hop-relay) · [SuperTux](https://github.com/gizlet/supertux)

### 2. Build an App or Custom Launcher (`kind = "app"`, `category = "app"`)

- **Rust + [`gizlet/rayui`](https://github.com/gizlet/rayui):** lightweight, gamepad-first native UI with batched analytical SDF rendering, sharing the Launcher's design tokens, offline multilingual IME, and Gizlet Sans fonts.
- **Flutter + [`gizlet/flutter_gizlet`](https://github.com/gizlet/flutter_gizlet):** full Flutter apps running directly on DRM/KMS via [`flutter-pi`](https://github.com/gizlet/flutter-pi) with hardware video playback and gamepad focus navigation.
- **OS capabilities ready out of the box:**
  - **Background audio:** add `background = ["audio"]` and report a media session (`rayui::media`, `gizlet_app.h`, or `GizletMediaSession`) so players can press **FN → Go Home and Keep Playing**. [Background audio](launcher/README.md#background-audio)
  - **Custom home launchers & Host Proxy:** declare [`permissions`](https://github.com/gizlet/gizlet/blob/main/docs/gizlet-toml.md#permissions) (`apps.read`, `apps.launch`, `status.read`, `system.open`, `device.control`, `fs.external`, `saves.manage`, `packages.manage`, `assets.scan`, `store.install`) and talk to `GIZLET_HOST_SOCK` (or `gizlet host`) once granted per profile; any app declaring `apps.read` or `apps.launch` can replace the built-in Home screen (hold **SELECT** at boot to return to the system home). [Custom launchers](launcher/README.md#custom-launchers)
  - **Built-in AI gateway:** call `http://127.0.0.1:8766/v1` with any OpenAI SDK (chat, speech, voices, transcription) — no API keys inside your app. [AI gateway](launcher/README.md#ai-for-apps)
  - **Background downloads, driverless printing & power control:** queue verified downloads with `gizlet download submit`, print PDFs via `gizlet print submit`, and request screen-off/awake leases on `/run/gizlet/power.sock`.

Examples: [LibreTV (影盒)](https://github.com/kidd365/gizlet-libretv) · [CloudWave (云音)](https://github.com/kidd365/gizlet-cloudmusic) · [Cat Calendar (喵历)](https://github.com/sid9017/catcalendar) · [Pocket Tomato](https://github.com/fboo/pomodoro-pocket) · [Bud Office](https://github.com/gizlet/bud-office) · [Audiofilus](https://github.com/gizlet/audiofilus) · [Gizlet Live](https://github.com/gizlet/live) · [Models Viewer](https://github.com/gizlet/models-viewer) · [Browser](https://github.com/gizlet/browser) · [Pocket Museum](https://github.com/gizlet/pocket-museum-launcher) · [Shelf Launcher](https://github.com/gizlet/shelf-launcher) · [Banana Linux Style Launcher](https://github.com/gizlet/banana-linux-style-launcher) · [rayui Gallery](https://github.com/gizlet/rayui-gallery)

### 3. Build a Service (`kind = "service"`)

Services are background daemons managed by `systemd` per profile — they keep running while games take the screen and across Launcher restarts.

- Keep the daemon in the foreground; stdout/stderr goes to `gizlet service logs <id>`.
- Persist configuration in `GIZLET_STATE_DIR` (survives updates and uninstalls) and sockets in `GIZLET_RUNTIME_DIR`.
- **Mandatory `settings` UI:** every service must ship a full-screen gamepad settings program (`settings = "bin/..."`) opened from **Settings → Services** (or **My Pocket → Services**), so users can sign in and configure it right on the handheld without SSH.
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

Examples: [Tailscale](https://github.com/gizlet/tailscale) · [Gizlet MQTT](https://github.com/reasno/gizlet-mqtt) · [Service contract](launcher/README.md#services)

### 4. Build a Shared Runtime (`kind = "runtime"`, Schema 3)

Want to write games or apps in **Java**, Python, Godot, LÖVE 2D, or another language/engine without bundling a 100 MB runtime into every single app? Package the runtime **once** as a shared read-only SquashFS layer at Layer 2.

Take **`runtime-java`** as an example:

1. **Build a slim `runtime.sqfs` on top of Runtime 1.** Package the arm64 JRE plus a small runner (`bin/java-run`) into a read-only SquashFS image. Align with Runtime 1's Debian `forky` arm64 ABI and **never duplicate** `libc6`, Mesa, ALSA, SDL2, or SDL3 — reuse `GIZLET_RUNTIME_1` (`/var/lib/gizlet/runtime/1`).
2. **Publish it as `kind = "runtime"` (manifest schema 3).** Runtime packages stay out of Store browsing lists, resolve transparently as transitive dependencies when an app installs or updates, and can be pre-downloaded, updated, or cleaned in **Settings → Runtimes**.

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

> **At runtime:** Gizlet OS installs shared runtimes once under `/var/lib/gizlet/packages/runtimes/`, loop-mounts the runner, its `runtimes`, and optional `payload` read-only under `/run/gizlet/mnt/`, invokes `<runner.entry> run --dir=... --entry=... --save=... [-- <args...>]` as the app's unprivileged user (with `GIZLET_RUNTIME_1`, `GIZLET_RUNNER_ROOT`, `GIZLET_PAYLOAD_ROOT`, and `GIZLET_RUNTIMES_JSON`), and retains unreferenced runtimes until explicitly removed via **Settings → Runtimes → Clean Unused**. Official examples: [`runtime-rag`](https://github.com/gizlet/runtime-rag), [`runtime-ppsspp`](https://github.com/gizlet/runtime-ppsspp), [`runtime-flycast`](https://github.com/gizlet/runtime-flycast), [`runtime-gizbox`](https://github.com/gizlet/runtime-gizbox), [`runtime-godot4`](https://github.com/gizlet/runtime-godot4), [`runtime-love`](https://github.com/gizlet/runtime-love), [`runtime-bunjs`](https://github.com/gizlet/runtime-bunjs), [`runtime-box64`](https://github.com/gizlet/runtime-box64), [`runtime-java`](https://github.com/gizlet/runtime-java), and [`runtime-python`](https://github.com/gizlet/runtime-python) · [`gizlet.toml` Schema 3 spec](https://github.com/gizlet/gizlet/blob/main/docs/gizlet-toml.md#kinds).

---

## System Highlights

- **Redesigned 60 FPS Gamepad-First Launcher (`rayui` SDF Rendering)** — Top bar with `L`/`R` bumper hints across **My Pocket** (`L2`/`R2` subviews: `Recent` 3D Cover Flow Shelf, `Games`, `Apps`, `Services`, `Launchers`, `Updates`), **Store** (16:9 Featured 3D Coverflow + curated categories + `X` 23-tag filter drawer), **My ROMs**, dynamic **Now Playing**, and **Settings** (including **Services**). Press **`Select`** anywhere in My Pocket, Store, or My ROMs for the zero-icon dense list + non-blurring live right-side search drawer; press **`Fn`** in the Launcher for the frosted 4×4 quick-settings & power drawer. Includes a **first-boot 3D Cover Flow language & setup wizard**, Light & Dark themes, English & Chinese UI, user-customizable Launcher BGM & 11 UI SFX in `GIZLETDATA/shared/launcher/` ([Custom audio](launcher/README.md#custom-launcher-music-and-sounds)), and third-party **Custom Home Launchers** ([Custom launchers](launcher/README.md#custom-launchers)).
- **Built-in My ROMs & Generic ROM Auto-Discovery** — Dedicated split-pane multi-card ROM & Port manager replacing legacy Emulation Center: indexes TF1, TF2, and OTG USB drives by filesystem UUID (remembering unplugged cards offline), syncs sharded per-platform asset rules across 36 DB-backed platforms, supports exact & generic (`generic = true`) ROM auto-discovery including single-ROM `.zip` inspection, and provisions offline direct-launch shells (`0.0.0-direct`) automatically when the required shared runtime (`runtime-rag`, `runtime-ppsspp`, `runtime-flycast`, …) is installed.
- **[Offline multilingual keyboard](launcher/README.md#multilingual-keyboard)** — Switch between English, Chinese pinyin and Japanese romaji (`Select` on full-screen keyboards, or the bottom-left `ABC / 拼音 / かな` key in the search sidebar) in profile names, local asset paths and live search in My Pocket, My ROMs, and Store. Pick a candidate with `L/R` and insert it with `Y`.
- **FN System Overlay, Launch Mini-Game & Background Audio** — Press **FN** over any running app to draw the kernel hardware overlay (`/dev/gizlet-osd` on RK3326 VOP & H700 DE33) for Continue, **Go Home and Keep Playing**, Quit, Now Playing controls, Downloads, Volume, Brightness, Music Volume, and **Sleep · Restart · Power Off** right inside every app (with safe OTA/download confirmations). While a game initializes DRM, `/dev/gizlet-osd` displays a hardware launch overlay with the app's icon and a playable bouncing **`g_` proton mini-game** (`A`/`Up` to jump) until the first frame flips. [System menu](launcher/README.md#system-menu)
- **Unified Virtual Xbox 360 Gamepad Bus (`gizlet-inputd`) & USB PC Gamepad Mode** — Built-in SoC controls plus external Bluetooth and USB gamepads route transparently through canonical virtual Xbox 360 pads (`gizlet-vpad/slot0..3`) using standard Linux `xpad` wire codes with rumble forwarding and per-controller management in **Settings → Controls** (alongside H700 joystick RGB LED controls). Explicit per-port USB switching (`Disabled` / `Host` / `Device`) in **Settings → USB** enforces 5 V VBUS safety interlocks: **Device (Computer Mode)** exposes a composite **CDC-NCM (`WINNCM`) + USB HID Gamepad** gadget for Gizlet Desktop management, zero-config reverse USB internet sharing, and **PC Gamepad Mode** (use the handheld as a wired USB controller; hold `SELECT + START` to exit).
- **Open Store, TF1 Drag-and-Drop, Wi-Fi Access & Virtual LAN** — Browse curated 16:9 Featured picks, `Games` / `Apps` / `Services` / `Launchers` grids, and instant search with Direct Lookup (`owner/repo`, `gizlet.io/owner/slug`, short ID), pre-install local asset checks, Stable/Dev channels, up to 2 GiB native packages, and optional DLCs (no account needed). Or plug your TF1 card into any Mac/PC to drop `.gzl`/`.gzla` files straight into `GIZLETDATA/apps/` (unpacked automatically in the background on boot with live progress badges). Sign in via **QR code** (**Settings → Gizlet Account**) to manage files, apps, logs, and updates over **Wi-Fi Access** (HTTPS / Browser HTTP) or join desktop-hosted networks via built-in **Virtual LAN** (`gizlet-lan`), plus per-network static IPv4 & custom DNS, **Wi-Fi Power Save** (with Cast/LAN arbitration), offline manual date & time + STUN/RIR auto time zone, and SSH. [Remote Connection](launcher/README.md#remote-connection)
- **PipeWire Audio & Peripherals** — System-wide PipeWire + WirePlumber live routing across onboard speakers/3.5mm, USB Audio DACs/headsets, Bluetooth A2DP/LE Audio (`FastStream`, `aptX LL`, `aptX`, `SBC-XQ`, `SBC`, `LC3`) / gamepads / BLE remotes, USB Ethernet, **AirPlay 2 / DLNA Screen Cast**, audio-only **AirPlay Audio (RAOP)** speaker streaming, and driverless IPP/AirPrint printing.
- **Performance Tuning, Optional Mali-G31 Driver & Unified Hardware Diagnostics** — **Settings → Performance** brings together RK3326 CPU / GPU (up to 600 MHz) / opt-in RAM DMC (up to 768 MHz) clock ranges (with red overclock/black-screen recovery notices and a pre-reboot warning dialog), the **Mali-G31 Graphics Driver** selector (`Mesa` default vs experimental **`gizlet/g31`** Rust driver on RK3326/H700 with automatic boot-time Mesa failsafe rollback), opt-in **ZRAM** memory compression, and **Speaker Tuning** (up to `+12 dB` soft-knee peak-limiting boost and per-SoC headroom / analog `Line Out` trim) with a sticky save bar. **Settings → System → Hardware Diagnostics** unifies resumable Automatic & Manual Compatibility Tests (`gizlet test`), Button / Rumble / RGB LED Test, responsive multi-SoC Audio & Speaker Diagnostics, pixel-accurate Screen Test, USB Route/Devices, LED controls, a 4-tab Hardware/Boot/Sleep report exporter (`gizlet diag`), and [`gizlet diag video`](launcher/README.md#video-diagnostics) (offscreen 1080p H.264 decode check, `--json` supported). [Hardware diagnostics](launcher/README.md#hardware-diagnostics)
- **Profiles, Kids Mode & Early-Boot Power Guard** — Separate local profiles with independent saves, favorites, custom launchers, and services; optional parent-PIN Kids Mode with an allowlisted Launcher; and a unified early-boot low-battery guard & offline charging screen.
- **Whole-System A/B OTA Updates with Rollback** — Signed background OTA updates for the entire OS — kernel (`Image`), DTBs, `boot.scr`, and base `rootfs.sqfs` (`b1-<8hex>`) via dual boot banks and an embedded initramfs, alongside content-addressed Runtime 1 (`r1-<8hex>`) and Launcher + CLI — automatically skipping unchanged base-system or Runtime layers, with unified **Stable / Dev** two-slot A/B rolling channels and automatic U-Boot / Launcher rollback if an update fails to boot.

---

## USB storage over OTG

Use a card with USB storage kernel support (included in current card images and whole-system A/B OTA updates). Disconnect any computer cable, then select **Settings → USB → Host** on a switchable port and connect a drive or card reader through an OTG adapter. R36S V30 and R36MAX2 share that port with onboard Wi-Fi. Use a powered hub for drives that need more power than the handheld can supply.

The system mounts supported FAT32, exFAT, ext4 and NTFS volumes read-only. Open **My ROMs** to scan and index them alongside TF1 and TF2. Reconnect a known volume to reuse its index. After changing files on a computer, select the volume in **My ROMs** and rescan it. Use **Settings → Storage → Eject** before disconnecting the drive or changing USB mode. Eject applies to all partitions on the selected disk and keeps the cached index.

## Supported Handhelds & Install

Gizlet OS builds per-SoC microSD card images that share the same read-only `rootfs`, System Runtime 1 (`1.sqfs`), Launcher, and Store:

- **Rockchip RK3326** (`gizlet-os-rk3326.img.gz`):
  - *Auto-detected:* **R36S** (original dual-RAM incl. R36S-V12 Panel 0 ST7703 & V30 NV3051D), **R36MAX2** (1024×768), **R36S V12 Clone** (8 GB eMMC), **G80C / G80CA**, **R36S V20**.
  - *Manual selection (`dtbs/selection.txt`):* **Kinhank K36**, **Anbernic RG351V** (Panel 1 NV3051D & Panel 2 ST7703 auto-probed), **Anbernic RG351MP**, **Powkiddy RGB20S** (NV3051D & ST7703 auto-probed), **Powkiddy RGB10X** (NV3051D & ST7703 auto-probed). [RK3326 guide](soc/rockchip/rk3326/README.md)
  - *Experimental, manual only:* [XiFan DC35V](soc/rockchip/rk3326/boards/xifan/dc35v/README.md) (RK915 SDIO Wi-Fi, partial hardware validation).
- **Rockchip RK3566** (`gizlet-os-rk3566.img.gz`, Mali-G52 MP2 / Panfrost, experimental / manual selection): **Anbernic RG353V / RG353VS / RG353M / RG353P / RG353PS** (MIPI DSI v1/v2 panel auto-probed; boots from TF1 without modifying internal eMMC). [RK3566 guide](soc/rockchip/rk3566/README.md)
- **Allwinner H700** (`gizlet-os-h700.img.gz` for LPDDR4 & `gizlet-os-h700-lpddr3.img.gz` for 2025/2026 LPDDR3 revisions, Mali-G31 MP2 / Panfrost, manual selection): **Anbernic RG35XX Plus / 2024 / H / SP / Pro**, **RG40XX H / V**, **RG34XX / SP**, **RG28XX**, **RG CubeXX** (DE33 `/dev/gizlet-osd` overlay, joystick RGB LEDs on RG40XX H/V & RG CubeXX). [H700 guide](soc/allwinner/h700/README.md)
- **Allwinner A133 / A133P** (`gizlet-os-a133.img.gz`, PowerVR GE8300 via mainline `drm/imagination` + Mesa Vulkan / Zink): **TRIMUI Brick Pro** (`TG4040`, 6-panel DSI auto-probe, onboard XR829 Wi-Fi & Bluetooth, Hall-effect sticks; boots from TF without modifying internal eMMC). [A133 guide](soc/allwinner/a133/README.md)

Use the **[Gizlet desktop app](https://gizlet.io/install)** (macOS / Windows) to flash a fresh 4-partition microSD card or update an existing 3- or 4-partition card while preserving user data. Always keep your stock TF1 as a backup. See the [RK3326 guide](soc/rockchip/rk3326/README.md) and sibling SoC guides for board selection, TF2/eMMC mounts, and local flashing (`flash.sh` / `flash.ps1`).

---

## Repository Layout

Where a new file goes: [AGENTS.md](AGENTS.md#where-new-code-goes).

| Path | Role |
| --- | --- |
| `soc/` | Per-SoC U-Boot, Linux 7.1.2 kernel, per-board DTBs (`boards/<brand>/<model>/`), panel probing, and card layout ([RK3326](soc/rockchip/rk3326/README.md) · [RK3566](soc/rockchip/rk3566/README.md) · [H700](soc/allwinner/h700/README.md) · [A133](soc/allwinner/a133/README.md)) |
| `rootfs/` | Locked Debian `trixie` arm64 base packages, PipeWire/WirePlumber, `gizlet-usb-mode`, A/B OTA boot & storage v2 scripts, and system config |
| [`runtime/`](runtime/README.md) | System Runtime 1 (`1.sqfs`, one directory per component): Debian `forky` libs, Mesa 26.3.2, optional `g31` driver, raylib 6.0 & 6.2, SDL2 & SDL3, GStreamer, PipeWire ALSA plugins, `gptokeyb2`, PDFium, JPEG 62 & 8, PNG, FreeType, OpenGL, OpenAL Soft, `C.UTF-8` locale, Gizlet Sans |
| [`launcher/`](launcher/README.md) | 15-crate layered Rust + `rayui` handheld Launcher, `gizlet` CLI, Store, My ROMs & sharded asset scanner, `gizlet-inputd` virtual gamepad bus, Host Proxy, AI gateway, Wi-Fi Access, Virtual LAN UI, Performance tuning, Hardware Diagnostics, and System UI |
| `services/` | Programs that run without the Launcher: embedded A/B `initramfs`, boot splash (`splash`), power daemon (`power`), headphone jack (`audio-jack`), speaker boost (`audio-boost`), and `session` |
| `examples/` | Minimal example packages (e.g. `print-worksheet`) |
| `targets/` | Per-SoC SD card image assembly and QEMU / image / A/B OTA / storage-v2 / print / inbox test suites |
| [`third_party/`](third_party/README.md) | Pinned upstream sources with consolidated pre-applied patches (Linux 7.1.2, U-Boot, TF-A, rkbin, Mesa, `g31`, SDL2, SDL3, raylib, firmware, `gizlet/rocknix`, `rk915`, `gptokeyb2`, `gizlet-lan`) and licenses |
| [`devops/`](devops/bazel/krun/README.md) | Bazel rules, `libkrun` build microVM, modular QEMU tests, flashing, doc-link checks, and release scripts |

---

## Build from Source

Install **Bazel 9.3.3** on an Apple Silicon Mac (no other build tools needed; Bazel runs native Linux stages and image tests inside a hermetic `libkrun` microVM — see [Build VM](devops/bazel/krun/README.md)) or on an ARM64 Linux host.

```sh
# Build the RK3326 / RK3566 / H700 (LPDDR4 & LPDDR3) / A133 card images
bazel build --config=rk3326 //targets/sd_image/soc/rockchip/rk3326:gizlet-os-rk3326
bazel build --config=rk3566 //targets/sd_image/soc/rockchip/rk3566:gizlet-os-rk3566
bazel build --config=h700   //targets/sd_image/soc/allwinner/h700:gizlet-os-h700 \
                            //targets/sd_image/soc/allwinner/h700:gizlet-os-h700-lpddr3
bazel build --config=a133   //targets/sd_image/soc/allwinner/a133:gizlet-os-a133

# Run every test CI and the releases run: image, rootfs, QEMU boot, A/B OTA, storage-v2
# migration, print and inbox, the Launcher's unit tests, Runtime 1, the boot splash,
# power and scripts. On a Mac the host C tests are skipped under --config=rk3326;
# run them without it.
bazel test --config=rk3326 --test_output=errors --local_test_jobs=1 \
  //targets/sd_image/soc/rockchip/rk3326:release_tests
```

For hardware tests, run [Dev card images](.github/workflows/dev-cards.yml) on `main` with the currently published `vX.Y.Z-dev.N` tag. It verifies the signed OTA manifest and builds the corresponding commit. Download the test images, source commit and SHA-256 checksums from the Actions run within 14 days. These images are separate from the signed OTA and the stable card catalog. Flash a spare card for testing.

## Contributing

Pull requests and issues are welcome across all Gizlet repositories ([Gizlet Contribution Policy](https://github.com/gizlet/.github/blob/main/CONTRIBUTING.md)). Because our builds and reviews run on local / self-hosted runners, **external PRs may stay pending and are not merged directly** — maintainers screen and re-review them with our internal AI workflow, fix any issues, and re-open useful contributions as internal PRs through our full CI and code review pipeline with **`Co-authored-by`** credit (closing PRs that contain nothing useful).

For `gizlet/os`, external contributions are primarily focused on **real-hardware board bring-up, board-specific fixes, new SoC family bring-up, and on-device testing**. Read the [Contribution Guide](CONTRIBUTING.md) ([简体中文](CONTRIBUTING.zh-CN.md)) for per-track code boundaries, rules for SoC-driven `launcher/` changes, the minimum AI model policy (**Gemini 4 Neon+**, **Claude Opus 5.5+**, or **GPT-6.3 Astra+**), local Bazel & real-hardware verification (`gizlet test all`), and the [PR template](.github/pull_request_template.md).

## CI, Releases & License

- **CI & Review** — Internal PRs require `Bazel build and test (R36S)` and `Codex Code Review` via the shared [Gizlet workflows](https://github.com/gizlet/.github). Triage starts `/codex-review` first and posts `/ci` automatically once the review passes (writers can still comment `/ci` or `/ci full` at any time). `/ci` uses the [selection rules](.github/ci/build_scope.py) on `main`: documentation changes run link checks, changes local to one SoC (or Allwinner common) run those platforms' full jobs, shared userspace changes run the complete RK3326 `release_tests` suite plus card image and `image_test`/`rootfs_test` on the other boards (adding QEMU `boot_test` on any board whose SoC tree is also touched), and workflow, build-tool, `third_party/`, unknown changes or pushes to `main` run all four platforms with QEMU. A writer can request all four with `/ci full` or the **Build** workflow's `full` input.
- **Releases:** Pushing a `vMAJOR.MINOR.PATCH` tag publishes all five signed card images plus signed whole-system A/B OS updates (`Image`, DTBs, `rootfs.sqfs`), System Runtime 1 SquashFS, and the Launcher + CLI bundle to `gizlet.io` (stable channel) with the signed manifest attached to GitHub Releases; every push to `main` publishes a signed development whole-system A/B OS + Runtime + Launcher OTA (`?channel=dev`).
- **License:** Original code in this repository is licensed under the [Apache License 2.0](LICENSE). Third-party system components retain their upstream licenses; see [third_party/README.md](third_party/README.md).
