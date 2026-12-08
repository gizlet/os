# Gizlet runtime

A Gizlet runtime is the set of libraries that launchers and apps run against, separate from the read-only base: base updates do not change what apps see, and a runtime can be updated without writing a new card. It is not specific to one board: runtime 1 serves any arm64 Gizlet OS device.

Runtime 1 holds Debian trixie's own builds of glibc, Mesa 25.0, libdrm and their dependencies, locked in [packages.lock.json](packages.lock.json) from [packages.json](packages.json) with `"required": false`, so it carries libraries only. Mesa brings every Gallium driver Debian builds, Panfrost among them, and llvmpipe, which renders on the CPU where no GPU driver is available. llvmpipe compiles shaders with LLVM at run time, so the runtime carries libLLVM 19.

The runtime carries PDFium from [pdfium-binaries](https://github.com/bblanchon/pdfium-binaries) `chromium/8193`, built without V8 and XFA. The Launcher's CLI loads it to print. Its license and those of the libraries built into it are in `share/doc/pdfium/copyright`. [Manifest](../third_party/pdfium/repositories.bzl)

The runtime provides raylib 6.0 as `libraylib.so.600`, built for DRM with OpenGL ES 3.0 through EGL and GBM. It uses the launcher's vendored raylib-sys sources and presents frames by flipping scanout buffers. Apps can link against the runtime library with `-l:libraylib.so.600` and run through `gizlet-run`. [raylib build](build_raylib.sh)

A card carries it as `/data/device/runtime/1.sqfs` on the data partition, a read-only SquashFS image that every profile shares. `gizlet-mount-data` mounts every `runtime/*.sqfs` beside its file, so runtime 1 appears at `/data/device/runtime/1`:

| Path | Contents |
| --- | --- |
| `lib/` | glibc with its loader `ld-linux-aarch64.so.1`, libglvnd's `libEGL.so.1` and `libGLESv2.so.2`, Mesa's `libEGL_mesa.so.0`, `libgbm.so.1` and `libgallium`, libdrm, LLVM, raylib, and PDFium's `libpdfium.so`, which draws PDF pages for printers that read only raster |
| `lib/alsa-lib/` | ALSA BlueALSA PCM and CTL plugins (`libasound2-plugin-bluez`) loaded automatically by Runtime 1's `libasound` when `/run/gizlet-asound.conf` routes sound to a Bluetooth speaker |
| `lib/dri/`, `lib/gbm/` | Mesa's drivers and its GBM backend |
| `share/glvnd/egl_vendor.d/` | The EGL vendor file naming Mesa |
| `share/doc/PACKAGE/copyright` | Each package's copyright and license |
| `bin/gizlet-run` | Runs a program with the runtime's loader, libraries, drivers and writable cache directories (`XDG_CACHE_HOME`, `MESA_SHADER_CACHE_DIR`, per-runtime `GST_REGISTRY_1_0`) |
| `bin/gizlet-gl-info` | Prints the OpenGL ES renderer and checks an off-screen render |
| `release-tag` | The Git release tag, present in published Runtime images |

Fresh cards include the runtime built with the image. The card writer's `--update` mode preserves the existing runtime on the data partition.

## Shared Fonts

Gizlet Sans combines Atkinson Hyperlegible Next, Noto Sans CJK SC, and Phosphor Icons in that order. Han characters shared by more than one language use the default Simplified Chinese form. Bazel pins the source files and FontTools by SHA-256 and builds the two static TrueType faces for the Runtime.

Gizlet OS sets `GIZLET_FONT_DIR` to the selected Runtime generation's `share/fonts` directory for the Launcher and for packages. Applications can load `GizletSans-Regular.ttf` or `GizletSans-Bold.ttf` with raylib `LoadFontEx`, passing the codepoints they need. `phosphor-icons.json` maps icon names to integer codepoints. The OFL and MIT notices are in the same directory. An older Runtime can leave the variable unset, so cross-version packages should provide a fallback or tell users how to update.

Local Runtime reloads and signed OTA select fonts together with the rest of the Runtime. New launches see the selected generation and running processes retain their original font directory.

## Activating a new build

Copy a trusted runtime 1 image to the device and run this command as root:

```sh
gizlet system reload-runtime /home/gizlet-runtime-1.sqfs
```

The command copies the image into a new directory, mounts it read-only and checks that it can load the factory Launcher. New `gizlet run` invocations and Launcher starts resolve the active runtime directory when they start. Running programs keep their original runtime mount until reboot. The active image persists across reboots, and the next boot removes older generations after successfully restoring the active one. If the active image fails to mount or validate on boot, the OS falls back to the card's `1.sqfs`.

This command accepts local images and requires a compatible runtime 1 build. Install a Launcher and CLI release that supports runtime reloading if you use a separate Launcher bundle. Keep each mounted image intact and use the reload command to activate another build.

## Graphics probe

```sh
/data/device/runtime/1/bin/gizlet-run /data/device/runtime/1/bin/gizlet-gl-info
```

The probe requests an OpenGL ES 3.0 context. The R36S should report `Mali-G31 (Panfrost)` on `/dev/dri/renderD128`. QEMU, without a render node, reports llvmpipe on EGL's surfaceless platform. [Build](build_runtime.sh) · [Probe](gl-info.c)

```sh
bazel build --config=r36 //runtime:gizlet-runtime-1
```
