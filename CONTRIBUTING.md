# Contributing to Gizlet OS

[简体中文](CONTRIBUTING.zh-CN.md) · [Gizlet Org Policy](https://github.com/gizlet/.github/blob/main/CONTRIBUTING.md) · [README](README.md) · [PR Template](.github/pull_request_template.md)

Thank you for your interest in bringing **Gizlet OS** to more ARM64 handhelds.

---

## 1. How External Contributions Are Handled

Like all open-source repositories under [`github.com/gizlet`](https://github.com/gizlet/.github/blob/main/CONTRIBUTING.md), **`gizlet/os` accepts both Pull Requests and Issues, and handles external PRs much like Issues rather than merging them directly**:

- **Why external PRs are not merged directly:** Gizlet repositories run Bazel builds, QEMU tests, and code reviews on **local / self-hosted runners**. For security and workflow consistency, fork PRs do not automatically trigger CI and are never merged directly.
- **Expect PRs to stay pending:** All external PRs **may remain pending** and will **not** be merged promptly or directly.
- **AI screening → internal re-review & new internal PR:** Maintainers use our internal AI workflow to screen and re-review incoming PRs and Issues. When a PR or Issue contains useful hardware bring-up work, fixes, or ideas, we refine and fix any remaining issues internally and **open a new internal PR** from a repository branch to go through our full internal review pipeline (including `Codex Code Review`, self-hosted Bazel CI, and maintainer checks).
- **`Co-authored-by` credit:** Whenever your **PR or Issue** is adopted, we credit you as a **Co-Author** via a git **`Co-authored-by`** trailer when our internal PR lands, and close the original PR or Issue with a link to the merged internal PR.
- **Direct closure when not useful:** If a PR contains nothing useful (for example, unverified guesswork, broken or low-value changes, or edits without verifiable hardware value), it will be **closed directly**.

### Why Do We Handle PRs and Issues This Way?

Contributors reasonably ask: if external PRs are not merged directly, why accept both PRs and Issues in this workflow?

- **A PR expresses your intent more precisely — and a clear Issue works too:** Opening a PR lets you express what you want to do with concrete code, device trees, and diffs, which is often far more precise than prose alone. Of course, explaining the problem, idea, or hardware details clearly in an Issue works just as well.
- **Both maintainers and our AI understand your PR or Issue, then re-open it internally:** Whether you submit a PR or an Issue, maintainers — together with our AI workflow — read and understand what you are trying to accomplish. We then refine or re-implement the change on an internal branch and **open a new internal PR** so it can safely go through our self-hosted CI and full review pipeline.
- **Adopting either your Issue or your PR makes you a Co-Author — direct merge is not what makes you a collaborator:** Whenever we adopt your **Issue or PR**, we add you as a **Co-Author** via git's **`Co-authored-by`** trailer when the internal PR lands. That means **your code does not have to be directly merged for you to become a collaborator on Gizlet OS** — both an adopted PR and a clear, adopted Issue earn you Co-Author attribution in git history and on GitHub.

---

## 2. Current Contribution Scope

External contributions to `gizlet/os` are currently **primarily focused on real-hardware board bring-up, board-specific hardware fixes, new SoC family bring-up, and on-device hardware testing**.

General Launcher UX/feature changes, Store/network/service refactors, or speculative changes without physical hardware verification are **out of scope** unless explicitly agreed upon in an Issue beforehand.

Contributions are divided into two tracks with strictly enforced code boundaries:

| Track | Scope | Pre-PR Issue Required? | `launcher/` Edits Allowed? |
| --- | --- | --- | --- |
| **Track 1 — Existing SoC Board** *(Recommended)* | Add or fix a handheld board profile under an existing SoC family (`rockchip/rk3326`, `rockchip/rk3566`, `allwinner/h700`, `allwinner/a133`). | No (recommended for tricky hardware) | **No** |
| **Track 2 — New SoC Family** | Bring up a new ARM64 SoC family (for example Rockchip RK3562 such as NGP45HT). | **Yes** — confirm mainline Linux `7.1.2`, mainline U-Boot, and open-source GPU feasibility first | **Only under strict rules** (see [Section 4.3](#43-launcher-rules-for-track-2-only)) |

---

## 3. AI-Assisted Contributions & Minimum Model Policy

Low-level OS and board bring-up code (device trees, MIPI DSI panel init sequences, U-Boot/kernel patches, and hardware-facing Launcher hooks) has zero tolerance for subtle bugs: a minor hallucination can cause black screens, broken power rails, or regressions on other handhelds.

- **Minimum allowed AI models:** If you use AI coding tools to write, modify, or debug any code in this repository, you **must** use one of the following frontier reasoning models or newer:
  - **Google Gemini:** **Gemini 4 Neon** or newer
  - **Anthropic Claude:** **Claude Opus 5.5** or newer
  - **OpenAI:** **GPT-6.3 Astra** or newer
- **Disallowed models:** Smaller, older-generation, lightweight, or distilled models are **not accepted** for authoring kernel, U-Boot, device tree, build rule, or system-level Launcher changes.
- **Mandatory disclosure:** Every PR must truthfully disclose the AI tool(s) and exact model name(s) used (or explicitly state `None` if authored entirely without AI).
- **Full contributor accountability:** AI is only an assistant. You are responsible for understanding every line of your diff, running the required local Bazel tests, and verifying the built image on physical hardware. Unverified, AI-generated "blind" PRs that provide nothing useful will be closed directly.

---

## 4. Strict Code Scope Boundaries

Every PR should stay strictly inside the allowlist for its track and limit its diff to the single target board or SoC being brought up or fixed — this makes it far easier for our internal re-review to adopt your work cleanly.

### 4.1 Track 1 — Existing SoC Board Profile (Allowlist & Forbidden Zones)

**Allowed paths:**

- **Dedicated board directory (main work lives here):** `soc/<vendor>/<soc>/boards/<brand>/<model>/` (unbranded R36 handhelds go under `r36/`)
  - Board device tree (`gizlet-<model>.dts`) and panel init includes (`<model>-panel*.dtsi`), including board DT contracts (`/gizlet-audio`, `/gizlet-usb-ports`, `/gizlet-freq`) where applicable.
  - Board metadata (`board.bzl` on RK3326), localized `hint` labels (`en`, `zh-CN`, `zh-TW`, `ja`), and board `README.md`.
  - Board-scoped disk udev rules (`90-*-disks.rules`) matched strictly against the board's exact `compatible` string (never wildcarded across other boards).
  - Compiled DTB verification script (`verify.py`) checking critical properties, GPIOs, and panel DCS SHA-256 hashes (executed automatically by `image_test`). On RK3326, what boards have in common is already in [boards/common/board_checks.py](soc/rockchip/rk3326/boards/common/board_checks.py): call it with your board's values.
  - Only when strictly required: a board-scoped built-in kernel driver (e.g. `builtin_sources` in [rg351v/board.bzl](soc/rockchip/rk3326/boards/anbernic/rg351v/board.bzl)) whose entry point checks `of_machine_is_compatible()` so it is a complete no-op on every other board.
- **Minimal same-SoC registration points (append-only for the target board):**
  - `soc/<vendor>/<soc>/boards/registry.bzl` (e.g. [RK3326 registry](soc/rockchip/rk3326/boards/registry.bzl)): append the new board entry with **`detect = None` (manual selection)** by default. Never replace `BOARDS[0]` (the fallback board) or alter existing boards' detection rules. The build automatically generates `dtbs/boards.json` for desktop pickers and boot scripts — no Launcher or desktop app changes are needed.
  - `soc/<vendor>/<soc>/boot/update-models`: append the new DTB's root `model` string in matching order for `--update` safety checks.
  - `soc/<vendor>/<soc>/BUILD.bazel`: only minimal path exports when introducing a new board family under non-RK3326 SoCs (`rk3566`, `h700`, `a133`).
- **Optional upstream DTS pin (append-only):**
  - [third_party/rocknix/repositories.bzl](third_party/rocknix/repositories.bzl): append individual `.dts`/`.dtsi`/`.panel` files with SHA-256 **without** changing `_COMMIT` or modifying existing entries.
- **Documentation:**
  - `soc/<vendor>/<soc>/README.md`, [README.md](README.md), and [README.zh-CN.md](README.zh-CN.md) (must pass [doc_links.py](devops/scripts/doc_links.py)).

**Forbidden in Track 1:**

- `launcher/`, `rootfs/`, `runtime/`, `services/`, `examples/`
- Shared same-SoC files: `soc/<vendor>/<soc>/boot/` (U-Boot patches, `boot.cmd.in`, defconfig, `sdcard.cfg.in`), shared `soc/<vendor>/<soc>/kernel/` (`kernel.config` and shared patches), `soc/<vendor>/<soc>/config/`, `soc/<vendor>/<soc>/storage/`, `soc/<vendor>/<soc>/boards/common/`, `soc/<vendor>/common/`, and any other board's directory
- `devops/`, `.github/`, `.bazelrc`, `MODULE.bazel`, and unrelated `third_party/` packages

If a board truly requires a shared kernel config option or shared SoC patch, open an Issue first to discuss splitting it into a dedicated, reviewed prerequisite PR.

### 4.2 Track 2 — New SoC Family Bring-Up (Allowlist & Forbidden Zones)

Before writing code for a new SoC family, **open a proposal Issue** confirming:
1. Mainline Linux `7.1.2` support (or clean, minimal patches) for CPU, display, storage, audio, input, and power.
2. Mainline U-Boot support plus redistributable DDR TPL / BL31 / TF-A boot artifacts.
3. An open-source GPU driver path supported by Mesa (e.g. Panfrost / PanVK / mainline `drm/imagination` + PowerVR/Zink).

**Allowed new trees:**

- `soc/<vendor>/<soc>/`: self-contained SoC tree (`BUILD.bazel`, `card.bzl`, `image_templates.bzl`, `sdcard.cfg.in`, `boot/`, `kernel/`, `config/`, `storage/`, `boards/`, `rootfs_checks.py`, `README.md`).
- `targets/sd_image/soc/<vendor>/<soc>/BUILD.bazel`: wired into `gizlet_soc_image` in [targets/sd_image/soc/defs.bzl](targets/sd_image/soc/defs.bzl).

**Allowed minimal shared wiring:**

- [`.bazelrc`](.bazelrc): append `build:<soc>` platform flags only.
- `third_party/` pin files (such as [third_party/rkbin/repositories.bzl](third_party/rkbin/repositories.bzl), [third_party/rocknix/repositories.bzl](third_party/rocknix/repositories.bzl), and [third_party/README.md](third_party/README.md)): append-only SHA-256 pins and license notices for the new SoC without altering existing SoC pins.
- `devops/bazel/soc/tests/`: a card test, only if a new bootloader format is required. What is special about the new SoC's root filesystem is checked in its own `rootfs_checks.py`, as in [RK3566's](soc/rockchip/rk3566/rootfs_checks.py), and not in the shared [rootfs_test.py](devops/bazel/soc/tests/rootfs_test.py).
- [README.md](README.md) and [README.zh-CN.md](README.zh-CN.md).
- Strictly bounded hardware-facing changes in `launcher/` per [Section 4.3](#43-launcher-rules-for-track-2-only).

**Forbidden for external PRs (wired by maintainers in the internal PR):**

- `.github/workflows/` and `.github/ci/` (CI, triage, and release workflows)
- [devops/scripts/release.py](devops/scripts/release.py), [devops/scripts/release_test.sh](devops/scripts/release_test.sh), and `devops/secrets/`
- Core `rootfs/` security/storage/OTA plumbing, `runtime/` ABI, or unrelated `services/` unless explicitly approved in the proposal Issue

### 4.3 Launcher Rules (For Track 2 Only)

Track 2 PRs may touch `launcher/` **only** when a genuine SoC/hardware difference cannot be cleanly absorbed in the Linux kernel or Device Tree.

**Permitted hardware-facing touchpoints:**

- **TF2 card slot detection:** set `ENV{GIZLET_DISK_ROLE}="tf2"` in the board's udev rules ([rootfs/usr/lib/udev/rules.d/91-gizlet-disks.rules](rootfs/usr/lib/udev/rules.d/91-gizlet-disks.rules) dispatches `gizlet-disk@%k.service`); no changes to [launcher/src/system/tf2.rs](launcher/src/system/tf2.rs) or [launcher/crates/session/src/host_broker/removable.rs](launcher/crates/session/src/host_broker/removable.rs) are needed.
- **Audio mixer / speaker tuning:** [launcher/crates/device/src/audio_volume.rs](launcher/crates/device/src/audio_volume.rs), [launcher/crates/device/src/audio_tuning.rs](launcher/crates/device/src/audio_tuning.rs), and [launcher/crates/device/src/mixer.rs](launcher/crates/device/src/mixer.rs) — only when the codec topology cannot be expressed via `/gizlet-audio` DT properties.
- **Built-in gamepad normalization:** [launcher/crates/controllers/src/inputd](launcher/crates/controllers/src/inputd), [launcher/crates/device/src/input_resolve.rs](launcher/crates/device/src/input_resolve.rs), or [launcher/src/input.rs](launcher/src/input.rs) — prefer emitting standard Linux `EV_KEY`/`EV_ABS` gamepad codes in the kernel driver first.
- **Dedicated hardware peripherals & diagnostics:** [launcher/crates/device/src/rgb_leds.rs](launcher/crates/device/src/rgb_leds.rs) (joystick RGB sysfs effect controller), [launcher/crates/device/src/osd.rs](launcher/crates/device/src/osd.rs) (`/dev/gizlet-osd`), [launcher/crates/device/src/backlight.rs](launcher/crates/device/src/backlight.rs), and [launcher/crates/diagnostics/src](launcher/crates/diagnostics/src) probes.
- **Unconventional screen resolution / aspect-ratio layout fixes:** [launcher/src/ui](launcher/src/ui) — only if existing responsive layouts clip or misalign on the target display.

**Mandatory requirements for any `launcher/` change:**

1. **Capability / DT / sysfs probing only — zero board-name hardcoding:** Gate behavior on Device Tree contracts (`/gizlet-audio`, `/gizlet-freq`, `/gizlet-usb-ports`), standard sysfs (`/sys/class/backlight/*`, `/sys/class/power_supply/*`), or device capability checks. Hide features gracefully when hardware is absent. Never branch on marketing model strings (e.g. `if model == "NGP45HT"`).
2. **Never touch unrelated subsystems or invariants:** Do not alter Store install/replacement or profile save-preservation semantics (see [AGENTS.md](AGENTS.md)), OTA, account/sandbox permissions, Host Broker security rules, Wi-Fi Access, Virtual LAN, AirPlay, or unrelated UI flows.
3. **Separate commit + explicit justification:** Keep `launcher/` changes in dedicated commit(s) separate from `soc/` commits, and explain in the PR body why the kernel or Device Tree cannot handle the requirement.
4. **Unit tests & cross-board zero regression:** Add Rust unit tests covering the new hardware path and verify `bazel test --config=rk3326 //launcher:cargo_test`, existing screen-size layout tests (640×480, 720×720, 720×480, 1024×768), and RK3326 QEMU `boot_test`.

---

## 5. Hard Technical Red Lines

All hardware contributions must obey these non-negotiable engineering rules:

1. **Mainline kernel & open-source GPU only:** Build against the repository's pinned mainline Linux `7.1.2`, mainline U-Boot (or the existing RK3326 legacy U-Boot chain for RK3326 boards), and open-source Mesa GPU drivers. Vendor BSP kernels (`4.4`, `4.19`, `5.10`, etc.) and closed-source graphics blobs are rejected.
2. **Internal eMMC is strictly read-only:** Gizlet OS boots exclusively from the external TF1 microSD card and must never partition, format, or write to internal eMMC. Mount eMMC partitions strictly `ro,noload` under `/media/emmc/`.
3. **Safe 0 V boot on switchable USB OTG:** Never leave `regulator-boot-on` or `regulator-always-on` on switchable OTG VBUS regulators; declare physical USB ports via `/gizlet-usb-ports` with `default-mode = "disabled"` on switchable ports.
4. **Clean factory display timings:** Panel `*.dtsi` files must use only clean integer-divisible stock timings (no synthetic fractional modes), hexadecimal `wait=` values in `panel-generic-dsi`, `gizlet,full-panel-init;` where applicable, and full DCS sequence SHA-256 verification in `verify.py`.
5. **Manual selection by default (`detect = None`):** New boards on existing SoCs must default to manual selection via `GIZLETBOOT/dtbs/selection.txt` so they cannot misidentify or break auto-detection for existing devices.
6. **Hermetic, warning-free Bazel builds:** Pin every external download with SHA-256; do not fetch from the network inside build actions; every DTB must compile with zero `dtc` warnings and ship a passing `verify.py`.
7. **Preserve user data & install invariants:** Follow [AGENTS.md](AGENTS.md) — never weaken `--update` data-partition preservation or per-profile save preservation.

---

## 6. End-to-End Contribution Workflow

### Step 1 — Gather Hardware Facts Safely (Read-Only)

- Always keep the device's stock TF1 card untouched as a backup — **never write to the stock card**.
- Extract the stock DTB, panel init sequence, GPIO/ADC pinout, PMIC/codec/Wi-Fi chip details, and boot logs read-only.
- On RK3326 boards, boot an existing Gizlet OS card once on a spare TF card and inspect `uboot.log`, `gizlet.log`, and any auto-extracted eMMC DTBs via the Gizlet desktop app's Boot Logs viewer. See [soc/rockchip/rk3326/boards/template/README.md](soc/rockchip/rk3326/boards/template/README.md) and the per-SoC READMEs ([RK3326](soc/rockchip/rk3326/README.md) · [RK3566](soc/rockchip/rk3566/README.md) · [H700](soc/allwinner/h700/README.md) · [A133](soc/allwinner/a133/README.md)).

### Step 2 — Implement Within Scope

- Copy the matching board template or closest sibling board profile under `soc/<vendor>/<soc>/boards/`.
- Provide complete `verify.py` assertions for your compiled DTB and localized `hint` strings (`en`, `zh-CN`, `zh-TW`, `ja`) in `boards/registry.bzl`.
- Keep changes clean, minimal, and strictly within the allowed scope in [Section 4](#4-strict-code-scope-boundaries).

### Step 3 — Build & Run Automated Tests Locally

Build on an Apple Silicon Mac (Bazel 9.3.3 runs native Linux stages inside a hermetic `libkrun` microVM — see [devops/bazel/krun/README.md](devops/bazel/krun/README.md)) or an ARM64 Linux host:

```sh
# 1. Documentation links check (always required)
python3 -I devops/scripts/doc_links.py devops/scripts/doc_links.py

# 2. Build & test the target SoC (pick the one you modified)

# RK3326
bazel build --config=rk3326 //targets/sd_image/soc/rockchip/rk3326:gizlet-os-rk3326
bazel test --config=rk3326 --test_output=errors --local_test_jobs=1 \
  //devops/bazel/soc:runner_test \
  //soc/rockchip/rk3326:adc_keys_test \
  //soc/rockchip/rk3326:diag_parser_test \
  //soc/rockchip/rk3326:storage_test \
  //targets/sd_image/soc/rockchip/rk3326:image_test \
  //targets/sd_image/soc/rockchip/rk3326:rootfs_test \
  //targets/sd_image/soc/rockchip/rk3326:boot_test

# RK3566
bazel build --config=rk3566 //targets/sd_image/soc/rockchip/rk3566:gizlet-os-rk3566
bazel test --config=rk3566 --test_output=errors --local_test_jobs=1 \
  //targets/sd_image/soc/rockchip/rk3566:image_test \
  //targets/sd_image/soc/rockchip/rk3566:rootfs_test \
  //targets/sd_image/soc/rockchip/rk3566:boot_test

# H700
bazel build --config=h700 //targets/sd_image/soc/allwinner/h700:gizlet-os-h700 \
                          //targets/sd_image/soc/allwinner/h700:gizlet-os-h700-lpddr3
bazel test --config=h700 --test_output=errors --local_test_jobs=1 \
  //targets/sd_image/soc/allwinner/h700:image_test \
  //targets/sd_image/soc/allwinner/h700:image_lpddr3_test \
  //targets/sd_image/soc/allwinner/h700:rootfs_test \
  //targets/sd_image/soc/allwinner/h700:boot_test

# A133
bazel build --config=a133 //targets/sd_image/soc/allwinner/a133:gizlet-os-a133
bazel test --config=a133 --test_output=errors --local_test_jobs=1 \
  //targets/sd_image/soc/allwinner/a133:image_test \
  //targets/sd_image/soc/allwinner/a133:rootfs_test \
  //targets/sd_image/soc/allwinner/a133:boot_test

# 3. If Track 2 touched launcher/, also run Launcher tests + RK3326 release_tests
bazel test --config=rk3326 --test_output=errors --local_test_jobs=1 \
  //launcher:cargo_test \
  //targets/sd_image/soc/rockchip/rk3326:release_tests
```

### Step 4 — Flash a Spare Card & Verify on Physical Hardware

Real-hardware verification is **mandatory** before hardware bring-up changes can be adopted into an internal PR. Flash a **spare** microSD card:

```sh
# macOS / Linux (use --erase for a fresh card, --update for an existing Gizlet OS card)
devops/scripts/flash.sh --image bazel-bin/targets/sd_image/soc/<vendor>/<soc>/gizlet-os-<soc>.img \
  --disk /dev/diskN --erase
```

On Windows (elevated PowerShell), use [devops/scripts/flash.ps1](devops/scripts/flash.ps1). For manual-selection boards, write `<board>.dtb` into `GIZLETBOOT/dtbs/selection.txt` before booting.

On the handheld, complete **both**:

1. **Built-in compatibility test suite (`gizlet test all`):**
   - Run via **Settings → System → Hardware Diagnostics** or over SSH (`gizlet test all`). It executes the 19 automated checks + 4 manual checks in [launcher/src/compat_test.rs](launcher/src/compat_test.rs) and saves a redacted report on the card.
2. **Full Real-Hardware Acceptance Checklist:**
   - **Boot & Display:** Clean cold boot to boot splash and Launcher, correct resolution/orientation, no tearing/striping, backlight slider works and never goes pitch-black; record observed MIPI DSI panel ID (if probed).
   - **Controls & Rumble:** Every face button, D-pad, L1/L2/R1/R2, Start/Select, FN (or hold-Select), L3/R3, analog stick directions/deadzones, volume rocker, power button, and rumble (if present) verified in Button Test.
   - **Audio:** Clean speaker playback, clean 3.5 mm headphone output, automatic speaker ↔ headphone switching on jack plug/unplug.
   - **Power & Battery:** Accurate battery voltage/percentage, charging indicator and current direction when plugged in, clean power-off and reboot.
   - **Sleep & Wake:** Deep sleep / s2idle enters cleanly, resumes with display + controls + audio + Wi-Fi intact, no spurious wake button event.
   - **Connectivity:** Onboard or USB Wi-Fi scan/connect/transfer; Bluetooth scan/pair (if hardware present).
   - **USB OTG:** Switchable port boots safely at 0 V (`disabled`), works in `host` mode and `device` (USB Computer) mode as supported.
   - **Storage:** TF1 4-partition layout (`GIZLETDATA` exFAT at `/media/tf1`), TF2 auto-mount & safe eject (`/media/tf2`, if present), internal eMMC strictly read-only (`/media/emmc/`, if present).
   - **System Health:** `systemctl --failed` reports **`0 loaded units listed`**.
   - **Regression (when shared SoC or `launcher/` code is touched):** Verify at least one existing supported board boots and passes checks without regression.

### Step 5 — Open a PR (or Issue) & What Happens Next

- Open a pull request targeting `main` using [`.github/pull_request_template.md`](.github/pull_request_template.md) (or open an Issue with hardware facts, DTBs, and logs).
- **Expect pending status — external PRs are not merged directly:** Because our Bazel CI and review jobs run on local / self-hosted runners, fork PRs do not automatically trigger `/codex-review` or `/ci` and may stay pending while awaiting triage.
- **Internal AI screening, fixes, and new internal PR:** Maintainers use our internal AI workflow to understand, screen, and re-review your PR or Issue. If it contains useful changes, ideas, or verified hardware bring-up work, we refine and fix any remaining issues internally and **open a new internal PR** from a repository branch to run through our full internal review pipeline — including `Codex Code Review`, self-hosted Bazel CI ([`.github/ci/build_scope.py`](.github/ci/build_scope.py)), and maintainer checks.
- **`Co-authored-by` attribution:** Whenever your PR or Issue is adopted, we add a `Co-authored-by` trailer crediting you as a Co-Author when our internal PR lands, and close the original PR or Issue with a link to the merged internal PR.
- **Closed directly if not useful:** PRs that contain nothing useful (such as unverified speculative changes or missing real-hardware evidence) are closed directly.

---

## 7. PR Format & Evidence Requirements

To help our AI screening and internal re-review adopt your contribution accurately, every PR should follow these formatting rules:

### 7.1 PR Title

Use Conventional Commits style with the SoC and board scope:

- Track 1 (new board): `feat(<soc>): add <board> board profile` (e.g. `feat(rk3326): add foo-handheld board profile`)
- Track 1 (board fix): `fix(<soc>,<board>): <concise description>` (e.g. `fix(rk3326,rgb20s): correct ST7703 reset timing`)
- Track 2 (new SoC): `feat(<soc>): add <SoC> support for <board>` (e.g. `feat(rk3562): add RK3562 support for NGP45HT`)

### 7.2 Commit Hygiene

- Keep commits atomic and scoped to the single target board or SoC.
- Keep any permitted Track 2 `launcher/` changes in separate commit(s) from `soc/` commits.
- Do not include unrelated formatting edits, local scratch files, or binary build outputs.

### 7.3 Required PR Description Sections

Fill out **every** section of [`.github/pull_request_template.md`](.github/pull_request_template.md) without deleting sections:

1. **Contribution Track & Target Hardware** — Track 1 or Track 2, SoC, exact board model, PCB/screen revision, and proposal Issue link (required for Track 2).
2. **Summary & Scope Declaration** — Concise summary of changes, exact paths modified, and (if `launcher/` was modified in Track 2) explicit explanation of why the kernel/DT could not handle it.
3. **AI Assistance Disclosure** — Whether AI was used, the tool name, and the exact model name (must meet Gemini 4 Neon+ / Claude Opus 5.5+ / GPT-6.3 Astra+, or `None`).
4. **Local Build & Automated Verification** — Exact Bazel / `doc_links.py` commands run and their pass/fail results.
5. **Real-Hardware Acceptance Checklist** — All hardware items checked with brief observed results; any `N/A` item must note why the board lacks that hardware.
6. **Attached Evidence** — `gizlet test all` report/summary, `gizlet.log`, `uboot.log` (when applicable), and observed panel ID / boot notes.

> **Enforcement:** External PRs may stay pending and are never merged directly. Submissions with nothing useful — including PRs that omit hardware verification evidence, exceed the allowed scope without justification, or submit unverified AI output — will be closed directly.
