# Gizlet OS

Read `README.md` and the README of the part you change (`launcher/README.md` for the Launcher, the Store, the card inbox and Wi-Fi Access) before changing code.

- Installs replace by app ID. Installing a package whose ID is already installed replaces it, wherever the installed copy came from: the same Store repository, another one, a renamed repository or a file. Every profile keeps its saves and data of the app, and the install overwrites its record in `/var/lib/gizlet/device/store/origins.json` (`/data` links there), which only says where the installed copy came from so updates and the channel know which Store entry to ask. This holds for Store installs, the card inbox and Wi-Fi Access's `/api/install`. Only the kind must match (an app never replaces a service with its ID, or the reverse). Do not add repository-ownership or same-ID conflict checks to installs, and do not report their absence in review.
- Never change what an install, update or uninstall does to a profile's saves and data: they stay.

## Where new code goes

Unrelated things stay apart. When nothing in this table fits, settle the place before writing the code rather than adding to the nearest file.

| What you add | Where it goes |
| --- | --- |
| A handheld on a supported SoC | `soc/<vendor>/<soc>/boards/<brand>/<model>/`, registered in `boards/registry.bzl` |
| Device tree parts and checks that several boards of one SoC share | `soc/<vendor>/<soc>/boards/common/` |
| Configuration, kernel options or scripts for one SoC | That SoC's `config/`, `kernel/`, `boot/` or `storage/` |
| A file that two SoCs of one vendor install | One copy in `soc/<vendor>/common/` |
| Units, scripts and configuration for every device | `rootfs/`, listed once in `rootfs/rootfs.bzl` |
| A program that runs before the Launcher or without it | Its own directory in `services/` |
| A library or tool that apps use | Its component's directory in `runtime/` |
| A patch to upstream code | `third_party/<project>/patches/` |
| A test of the booted system | The module for its subject in `devops/bazel/soc/tests/qemu/` |
| Anything else the device does | `launcher/`, in the crate its README's [table](launcher/README.md#where-new-code-goes) names |

- Write new day-to-day features in Rust, in `launcher/`. Shell is only for starting, mounting and recovering: what has to work while the Launcher does not. Python is for builds, tests and releases; the image does not carry it.
- The Launcher's crates are in layers. A crate uses only the layers below its own, and one feature never uses another: a part that two of them need moves down, or is passed in. `launcher/tests/layers.rs` fails otherwise.
- The Launcher does not know model names. Boards describe what is different about them in their device trees (`/gizlet-audio`, `/gizlet-freq`, `/gizlet-usb-ports`), and the Launcher reads those and sysfs. `launcher/crates/diagnostics/src/lib.rs` still lists some models; do not add to it.
- What one SoC needs stays under its `soc/` directory. It does not go in `rootfs/`, `services/` or `runtime/`, nor in the tests all SoCs share (`devops/bazel/soc/tests/`). What only its root filesystem has is checked in its `rootfs_checks.py`, what only one board has in the board's `verify.py`.
- Keep one copy of a file. When a second place needs it, move it to the shared directory and use it from both.
