# Gizlet runtime

A Gizlet runtime is the set of libraries that launchers and apps run against, separate from the read-only base: base updates do not change what apps see, and a runtime can be updated without writing a new card. It is not specific to one board: runtime 1 serves any arm64 Gizlet OS device.

Runtime 1 builds its OpenGL stack from [Mesa 26.3.2](../third_party/mesa/README.md) with Panfrost for the Mali-G31, Zink for Vulkan-backed GPUs, and llvmpipe for CPU rendering. EGL, GBM, GLX and the DRI entry points use the same Gallium library (including `sun4i-drm_dri.so` and `zink_dri.so`). Debian forky supplies glibc, OpenSSL 3, libdrm, GLVND, the Vulkan loader, PanVK (`libvulkan_panfrost.so`), PowerVR (`libvulkan_powervr_mesa.so`), Lavapipe (`libvulkan_lvp.so`) and their dependencies, locked in [packages.lock.json](packages.lock.json) from [packages.json](packages.json). The Vulkan CPU fallback uses LLVM 22. Runtime 1 resolves all shared libraries from its own image.

Runtime 1 exposes `libpng16.so.16`, `libfreetype.so.6` and both JPEG ABIs. Debian supplies `libjpeg.so.62` (`LIBJPEG_6.2`). The [pinned libjpeg-turbo source](../third_party/libjpeg_turbo/repositories.bzl) builds `libjpeg.so.8` (`LIBJPEG_8.0`) with `WITH_JPEG8`. Applications keep their original SONAME requirements. The two ABIs cannot be substituted with a symlink. This software is based in part on the work of the Independent JPEG Group.

Earlier Runtime 1 images lack these four libraries. Packages that still support those images need to keep their own fallback copies until the new system runtime is available on the target device.

Runtime 1 also provides GLVND's `libOpenGL.so.0` and OpenAL Soft's `libopenal.so.1`. The relative `libopenal.so` alias supports dynamic loading by LWJGL 2. Desktop GLX and X11 dependencies stay in the relevant extension. Apps using HRTF or decoder presets can include `$GIZLET_RUNTIME_1/share` in `XDG_DATA_DIRS` to find `openal/hrtf` and `openal/presets`. Devices with an earlier Runtime 1 need a system update before installing packages that depend on these additions.

The runtime carries PDFium from [pdfium-binaries](https://github.com/bblanchon/pdfium-binaries) `chromium/8193`, built without V8 and XFA. The Launcher's CLI loads it to print. Its license and those of the libraries built into it are in `share/doc/pdfium/copyright`. [Manifest](../third_party/pdfium/repositories.bzl)

The runtime provides two raylib shared libraries side by side, both built for DRM with OpenGL ES 3.0 through EGL and GBM, presenting frames by flipping scanout buffers (`SUPPORT_DRM_CACHE`), with a `24 × 4096` render batch: 24 vertex buffers of 4,096 quads, about 624 KiB each, so every raylib process holds about 14.6 MiB of batch arrays and as much again in GL buffers. Beyond raylib's default image formats, both load JPEG (`SUPPORT_FILEFORMAT_JPG`), the usual format of album covers:

- **raylib 6.0** (`//runtime:raylib` → `libraylib.so.600`): built from the pinned upstream `raysan5/raylib` 6.0 archive with [raylib-es3.patch](../third_party/raylib/patches/raylib-es3.patch) and [raylib-alsa-resume.patch](../third_party/raylib/patches/raylib-alsa-resume.patch) ([Manifest](../third_party/raylib/repositories.bzl)), with its license notice in `share/doc/raylib-6.0/copyright`. The Launcher, `rayui` and existing 6.0 apps link against it (`-l:libraylib.so.600` or `GIZLET_RAYLIB_LIB=<os>/bazel-bin/runtime`).
- **raylib 6.2** (`//runtime:raylib62` → `libraylib.so.620`): built from the pinned upstream `raysan5/raylib` 6.2 archive with [raylib62-es3.patch](../third_party/raylib/patches/raylib62-es3.patch) and [raylib-alsa-resume.patch](../third_party/raylib/patches/raylib-alsa-resume.patch) ([Manifest](../third_party/raylib/repositories.bzl)), with its license notice in `share/doc/raylib-6.2/copyright`. New Rust (6.2 bindings) and C/C++ apps link against `bazel-bin/runtime/raylib62/libraylib.so` (`GIZLET_RAYLIB_LIB=<os>/bazel-bin/runtime/raylib62` or `-l:libraylib.so.620`). [raylib build](raylib/build_raylib.sh)
- **Shared Gizlet code:** both ES3 patches only add the calls into what the two versions share: [gizlet_drm.c](raylib/gizlet_drm.c) and [gizlet_app.c](raylib/gizlet_app.c) at the end of `rcore_drm.c`, and [gizlet_audio.c](raylib/gizlet_audio.c) in `raudio.c`. `//runtime:raylib_es3_patches_test` checks that both patches apply with `--fuzz=0` and make the same changes, apart from backports of what the other raylib has upstream, and that `ClosePlatform()` calls `GizletDrmClose()` before its own teardown. raylib frees the GBM device and surface before the EGL context and surface made from them, without releasing the context; with Mesa's glthread, the context's worker still ran on the freed screen, and every raylib program that closed its window died of SIGBUS. `GizletDrmClose()` releases the context, which finishes that work, and destroys the EGL objects while the GBM ones are still there.
- **Every drawn frame reaches the screen:** both patches cache 4 DRM framebuffers, one per buffer of Mesa's GBM surface (upstream 6.0 cached 3, so every 4th frame found no framebuffer and was dropped), and when the previous page flip is still pending, `SwapScreenBuffer()` waits for it (up to 3 × 20 ms) instead of throwing the new frame away. On an R36S V30 this raised the frames shown while switching Launcher pages from 64% to 100%. `GIZLET_DRM_STATS=1` logs the counters every 120 swaps; `skip_pending` and `fb_fail` should stay 0.

A card carries it as `/data/device/runtime/1.sqfs` on the data partition, a read-only SquashFS image that every profile shares. `gizlet-mount-data` mounts every `runtime/*.sqfs` beside its file, so runtime 1 appears at `/data/device/runtime/1`:

| Path | Contents |
| --- | --- |
| `lib/` | glibc with its loader `ld-linux-aarch64.so.1`, OpenSSL 3 (`libssl.so.3`, `libcrypto.so.3`), libglvnd's `libEGL.so.1` and `libGLESv2.so.2`, Mesa's `libEGL_mesa.so.0`, `libGLX_mesa.so.0`, `libgbm.so.1` and `libgallium`, Vulkan loader `libvulkan.so.1` and ICDs (`libvulkan_panfrost.so`, `libvulkan_powervr_mesa.so`, `libvulkan_lvp.so`), libdrm, LLVM, raylib (`libraylib.so.600` and `libraylib.so.620`), SDL2 (`libSDL2-2.0.so.0`, built slim for KMSDRM/GLES/Wayland client/ALSA/udev with lazy KMSDRM hardware cursor activation), SDL3 (`libSDL3.so.0`, built slim for KMSDRM/OpenGL/GLES/Vulkan/Wayland client/ALSA/udev with lazy KMSDRM hardware cursor activation), GStreamer, and PDFium's `libpdfium.so`, which draws PDF pages for printers that read only raster |
| `include/gizlet_app.h` | The app lifecycle and media session API that `libraylib.so.600` and `libraylib.so.620` export: the FN menu's focus, background audio and the Now Playing session. See [Background audio](../launcher/README.md#background-audio) |
| `lib/gstreamer-1.0/` | Selected GStreamer playback/codec plugins (`libgstlibav.so`, `libgstv4l2codecs.so`, etc.); the runtime's minimal LGPL-only FFmpeg libraries (`libav*.so.*`) exist solely as private backing libraries for `libgstlibav.so` (matching Debian's `gstreamer1.0-libav` SONAME) and are not part of the public app ABI |
| `lib/alsa-lib/` | Self-contained PipeWire ALSA PCM and CTL plugins (`libasound_module_{pcm,ctl}_pipewire.so`) loaded automatically by Runtime 1's `libasound` so `/etc/asound.conf`'s `default` device connects directly to `/run/pipewire/pipewire-0` |
| `lib/pipewire-0.3/`, `lib/spa-0.2/` | Minimal self-contained PipeWire client modules and SPA audio plugins matching Runtime 1's `libpipewire-0.3.so.0` and `share/pipewire/client.conf.d/10-gizlet.conf` |
| `lib/dri/`, `lib/gbm/` | Mesa's Gallium drivers and its GBM backend |
| `drivers/g31/` | Optional [gizlet/g31](../third_party/g31/repositories.bzl) Rust Mali-G31 userspace stack (`lib/libg31_core.so.1`, `libEGL_g31.so.0`, `libgbm.so.1`, `libGLX_g31.so.0`, `libvulkan_g31.so`, plus its EGL vendor JSON and Vulkan ICD manifest), isolated from default `lib/` and enabled per boot by `gizlet-run` when `/data/device/settings/gpu-driver.ini` selects `g31` on a Mali-G31 board (or via `GIZLET_GPU_DRIVER=g31`) |
| `lib/ossl-modules/` | OpenSSL 3 provider modules |
| `lib/locale/C.utf8/` | `C.UTF-8` locale data from Debian forky's `libc-bin`; `gizlet-run` sets `LOCPATH` to `lib/locale` and defaults `LANG=C.UTF-8` when unset or empty |
| `share/glvnd/egl_vendor.d/` | The EGL vendor file naming Mesa |
| `share/vulkan/icd.d/` | Vulkan ICD manifests (`panfrost_icd.json`, `powervr_mesa_icd.json`, `lvp_icd.json`) with relative `library_path` entries |
| `share/doc/PACKAGE/copyright` | Each package's copyright and license |
| `bin/gizlet-run` | Runs a program with the runtime's loader, libraries (preserving a non-empty caller `LD_LIBRARY_PATH` after `lib/`), EGL/DRI/GBM/Vulkan drivers (`VK_DRIVER_FILES`), OpenSSL modules, `LOCPATH`/`LANG=C.UTF-8` default, and writable cache directories (`XDG_CACHE_HOME`, `MESA_SHADER_CACHE_DIR`, per-runtime `GST_REGISTRY_1_0`) |
| `bin/gptokeyb2` | Gamepad-to-keyboard/mouse mapper (`PortsMaster/gptokeyb2`, paired with `lib/libinterpose.aarch64.so`), speaking the `GIZLET_UINPUT_SOCK` broker protocol |
| `bin/gizlet-gl-info` | Prints the OpenGL ES renderer and checks an off-screen render |
| `bin/gizlet-vk-info` | Enumerates Vulkan physical devices and reports `VK_KHR_display` / `VK_KHR_swapchain` support |
| `bin/gizlet-video-info` | Lists SDL2 video drivers and registered GStreamer V4L2 decoders, or runs one H.264 decoder against `share/gizlet/video-sample.h264` for [`gizlet diag video`](../launcher/README.md#video-diagnostics) |
| `share/openal/` | OpenAL Soft HRTF, presets and sample configuration |
| `runtime-id` | Content-derived Runtime 1 ID (`r1-<8hex>`), computed from the runtime's files so releases with an unchanged Runtime publish identical SquashFS images and SHA-256 digests |

Fresh cards include the runtime built with the image. The card writer's `--update` mode preserves the existing runtime on the data partition.

## Source layout

The top level holds what makes the whole image: [build_runtime.sh](build_runtime.sh), the `gizlet-run` starter, the Debian package lists and the Bazel rules. Each component has its own directory:

| Directory | Contents |
| --- | --- |
| `raylib/` | The raylib build, the Gizlet code both versions share, and their tests |
| `sdl/` | The SDL2 and SDL3 builds and their KMSDRM cursor test |
| `gptokeyb2/` | The gptokeyb2 build |
| `media/` | The FFmpeg and libjpeg-turbo builds and the PipeWire client |
| `fonts/` | Gizlet Sans: the pinned sources and their builder |
| `g31/` | The Mali-G31 defaults and the tests of the graphics stack |
| `probes/` | `gizlet-gl-info`, `gizlet-vk-info`, and `gizlet-video-info` with its sample |

A new component gets a directory of its own. The Bazel targets all stay in the `//runtime` package: app repositories build `//runtime:raylib` and link `bazel-bin/runtime/libraylib.so`. Patches to upstream code belong in [`third_party/`](../third_party/README.md), and what the base system installs instead of this image belongs in `services/` or `rootfs/`.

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

## Mali-G31 graphics

The launcher, raylib apps and programs that load Runtime 1’s libraries directly share the same [Mesa build](../third_party/mesa/README.md) by default. Runtime 1 also bundles the optional [gizlet/g31](../third_party/g31/repositories.bzl) Rust userspace Mali-G31 stack isolated under `drivers/g31/` (with its notice in `share/doc/g31/NOTICE`); on Mali-G31 boards (RK3326/PX30 and Allwinner H700/H616), **Settings → Performance → Graphics Driver** writes `/data/device/settings/gpu-driver.ini`, which `gizlet-run` latches once per boot into `/run/gizlet/gpu-driver` so every process in a boot uses the same driver (`GIZLET_GPU_DRIVER=mesa|g31` overrides for one launch, and `LIBGL_ALWAYS_SOFTWARE=1` forces Mesa software rendering). The DRM backend in raylib 6.0 uses the same ES3 attributes to count and retrieve EGL window configurations, matching the behavior in 6.2. The GLX vendor library in Runtime 1 lets Xwayland clients resolve the matching Gallium backend through the usual runtime-first library search order.

The [GLThread default](g31/00-gizlet-g31.conf) enables a GL command worker and respects Mesa’s application exceptions. Use `mesa_glthread=false` to disable the worker for one launch. A package that puts bundled drivers first may bypass these defaults.

The card, stable OTA and development OTA all use `//runtime:gizlet-runtime-1`. For manual testing, follow [local activation](#activating-a-new-build) and restart the launcher before testing an app from the menu. Keep the previous known-good runtime available for rollback. A subsequent OTA can select the runtime in its signed manifest.

## Video sample

[video-sample.h264](probes/video-sample.h264) contains two black 1920×1080 H.264 High 4.0 frames (IDR and P) with SPS and PPS in Annex B format. OpenH264 needs the second frame to emit the first one for this stream. The probe checks the first output frame. Generate the sample with FFmpeg and libx264 in `probes/`.

```sh
ffmpeg -f lavfi -i color=black:size=1920x1080:rate=30 -frames:v 2 -c:v libx264 \
  -profile:v high -level:v 4.0 -threads 1 -x264-params ref=1:bframes=0:scenecut=0 \
  -bsf:v 'filter_units=pass_types=7|8|5|1' -f h264 video-sample.h264
```

## Graphics probe

```sh
/data/device/runtime/1/bin/gizlet-run /data/device/runtime/1/bin/gizlet-gl-info
/data/device/runtime/1/bin/gizlet-run /data/device/runtime/1/bin/gizlet-vk-info
```

`gizlet-gl-info` requests an OpenGL ES 3.0 context: the R36S reports `Mali-G31 (Panfrost)` on `/dev/dri/renderD128`, while QEMU reports `llvmpipe` on EGL’s surfaceless platform. `gizlet-vk-info` enumerates Vulkan physical devices via `VK_DRIVER_FILES`: QEMU (and `LIBGL_ALWAYS_SOFTWARE=1`) reports Lavapipe (`llvmpipe`), while hardware Panfrost/PowerVR boards auto-enable `PAN_I_WANT_A_BROKEN_VULKAN_DRIVER=1` / `PVR_I_WANT_A_BROKEN_VULKAN_DRIVER=1` and omit `lvp_icd.json` so Vulkan applications target the hardware GPU instead of falling back to CPU Lavapipe. [Build](build_runtime.sh) · [GL Probe](probes/gl-info.c) · [Vulkan Probe](probes/vk-info.c)

```sh
bazel build --config=rk3326 //runtime:raylib //runtime:raylib62 //runtime:gizlet-runtime-1
```
