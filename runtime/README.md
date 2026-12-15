# Gizlet runtime

A Gizlet runtime is the set of libraries that launchers and apps run against, separate from the read-only base: base updates do not change what apps see, and a runtime can be updated without writing a new card. It is not specific to one board: runtime 1 serves any arm64 Gizlet OS device.

Runtime 1 builds its OpenGL stack from [Mesa 26.3.2](../third_party/mesa/README.md) with Panfrost for the Mali-G31 and llvmpipe for CPU rendering. EGL, GBM, GLX and the DRI entry points use the same Gallium library. Debian forky supplies glibc, OpenSSL 3, libdrm, GLVND, the Vulkan loader, PanVK, Lavapipe and their dependencies, locked in [packages.lock.json](packages.lock.json) from [packages.json](packages.json). The Vulkan CPU fallback uses LLVM 22. Runtime 1 resolves all shared libraries from its own image.

Runtime 1 exposes `libpng16.so.16`, `libfreetype.so.6` and both JPEG ABIs. Debian supplies `libjpeg.so.62` (`LIBJPEG_6.2`). The [pinned libjpeg-turbo source](../third_party/libjpeg_turbo/repositories.bzl) builds `libjpeg.so.8` (`LIBJPEG_8.0`) with `WITH_JPEG8`. Applications keep their original SONAME requirements. The two ABIs cannot be substituted with a symlink. This software is based in part on the work of the Independent JPEG Group.

Earlier Runtime 1 images lack these four libraries. Packages that still support those images need to keep their own fallback copies until the new system runtime is available on the target device.

Runtime 1 also provides GLVND's `libOpenGL.so.0` and OpenAL Soft's `libopenal.so.1`. The relative `libopenal.so` alias supports dynamic loading by LWJGL 2. Desktop GLX and X11 dependencies stay in the relevant extension. Apps using HRTF or decoder presets can include `$GIZLET_RUNTIME_1/share` in `XDG_DATA_DIRS` to find `openal/hrtf` and `openal/presets`. Devices with an earlier Runtime 1 need a system update before installing packages that depend on these additions.

The runtime carries PDFium from [pdfium-binaries](https://github.com/bblanchon/pdfium-binaries) `chromium/8193`, built without V8 and XFA. The Launcher's CLI loads it to print. Its license and those of the libraries built into it are in `share/doc/pdfium/copyright`. [Manifest](../third_party/pdfium/repositories.bzl)

The runtime provides two raylib shared libraries side by side, both built for DRM with OpenGL ES 3.0 through EGL and GBM, presenting frames by flipping scanout buffers (`SUPPORT_DRM_CACHE`, `8 × 4096` render batch). Beyond raylib's default image formats, both load JPEG (`SUPPORT_FILEFORMAT_JPG`), the usual format of album covers:

- **raylib 6.0** (`//runtime:raylib` → `libraylib.so.600`): built from the pinned upstream `raysan5/raylib` 6.0 archive with [raylib-es3.patch](raylib-es3.patch) and [raylib-alsa-resume.patch](raylib-alsa-resume.patch) ([Manifest](../third_party/raylib/repositories.bzl)), with its license notice in `share/doc/raylib-6.0/copyright`. The Launcher, `rayui` and existing 6.0 apps link against it (`-l:libraylib.so.600` or `GIZLET_RAYLIB_LIB=<os>/bazel-bin/runtime`).
- **raylib 6.2** (`//runtime:raylib62` → `libraylib.so.620`): built from the pinned upstream `raysan5/raylib` 6.2 archive with [raylib62-es3.patch](raylib62-es3.patch) and [raylib-alsa-resume.patch](raylib-alsa-resume.patch) ([Manifest](../third_party/raylib/repositories.bzl)), with its license notice in `share/doc/raylib-6.2/copyright`. New Rust (6.2 bindings) and C/C++ apps link against `bazel-bin/runtime/raylib62/libraylib.so` (`GIZLET_RAYLIB_LIB=<os>/bazel-bin/runtime/raylib62` or `-l:libraylib.so.620`). [raylib build](build_raylib.sh)

A card carries it as `/data/device/runtime/1.sqfs` on the data partition, a read-only SquashFS image that every profile shares. `gizlet-mount-data` mounts every `runtime/*.sqfs` beside its file, so runtime 1 appears at `/data/device/runtime/1`:

| Path | Contents |
| --- | --- |
| `lib/` | glibc with its loader `ld-linux-aarch64.so.1`, OpenSSL 3 (`libssl.so.3`, `libcrypto.so.3`), libglvnd's `libEGL.so.1` and `libGLESv2.so.2`, Mesa's `libEGL_mesa.so.0`, `libGLX_mesa.so.0`, `libgbm.so.1` and `libgallium`, Vulkan loader `libvulkan.so.1` and ICDs (`libvulkan_panfrost.so`, `libvulkan_lvp.so`), libdrm, LLVM, raylib (`libraylib.so.600` and `libraylib.so.620`), SDL2 (`libSDL2-2.0.so.0`, built slim for KMSDRM/GLES/Wayland client/ALSA/udev), GStreamer, and PDFium's `libpdfium.so`, which draws PDF pages for printers that read only raster |
| `include/gizlet_app.h` | The app lifecycle and media session API that `libraylib.so.600` and `libraylib.so.620` export: the FN menu's focus, background audio and the Now Playing session. See [Background audio](../launcher/README.md#background-audio) |
| `lib/gstreamer-1.0/` | Selected GStreamer playback/codec plugins (`libgstlibav.so`, `libgstv4l2codecs.so`, etc.); the runtime's minimal LGPL-only FFmpeg libraries (`libav*.so.*`) exist solely as private backing libraries for `libgstlibav.so` (matching Debian's `gstreamer1.0-libav` SONAME) and are not part of the public app ABI |
| `lib/alsa-lib/` | ALSA BlueALSA PCM and CTL plugins (`libasound2-plugin-bluez`) loaded automatically by Runtime 1's `libasound` when `/run/gizlet-asound.conf` routes sound to a Bluetooth speaker |
| `lib/dri/`, `lib/gbm/` | Mesa's Gallium drivers and its GBM backend |
| `lib/ossl-modules/` | OpenSSL 3 provider modules |
| `share/glvnd/egl_vendor.d/` | The EGL vendor file naming Mesa |
| `share/vulkan/icd.d/` | Vulkan ICD manifests (`panfrost_icd.json`, `lvp_icd.json`) with relative `library_path` entries |
| `share/doc/PACKAGE/copyright` | Each package's copyright and license |
| `bin/gizlet-run` | Runs a program with the runtime's loader, libraries, EGL/DRI/GBM/Vulkan drivers (`VK_DRIVER_FILES`), OpenSSL modules and writable cache directories (`XDG_CACHE_HOME`, `MESA_SHADER_CACHE_DIR`, per-runtime `GST_REGISTRY_1_0`) |
| `bin/gizlet-gl-info` | Prints the OpenGL ES renderer and checks an off-screen render |
| `bin/gizlet-vk-info` | Enumerates Vulkan physical devices and reports `VK_KHR_display` / `VK_KHR_swapchain` support |
| `share/openal/` | OpenAL Soft HRTF, presets and sample configuration |
| `runtime-id` | Content-derived Runtime 1 ID (`r1-<8hex>`), computed from the runtime's files so releases with an unchanged Runtime publish identical SquashFS images and SHA-256 digests |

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

## Mali-G31 graphics

The launcher, raylib apps and programs that load Runtime 1’s libraries directly share the same [Mesa build](../third_party/mesa/README.md). The DRM backend in raylib 6.0 uses the same ES3 attributes to count and retrieve EGL window configurations, matching the behavior in 6.2. The GLX vendor library in Runtime 1 lets Xwayland clients resolve the matching Gallium backend through the usual runtime-first library search order.

The [GLThread default](00-gizlet-g31.conf) enables a GL command worker and respects Mesa’s application exceptions. Use `mesa_glthread=false` to disable the worker for one launch. A package that puts bundled drivers first may bypass these defaults.

The card, stable OTA and development OTA all use `//runtime:gizlet-runtime-1`. For manual testing, follow [local activation](#activating-a-new-build) and restart the launcher before testing an app from the menu. Keep the previous known-good runtime available for rollback. A subsequent OTA can select the runtime in its signed manifest.

### Testing the experimental Rust driver

The [G31 development repository rule](../third_party/g31/repositories.bzl) consumes two files from the same [gizlet/g31](https://github.com/gizlet/g31) package. Supply a directory URL ending at the package root and the reviewed SHA-256 of `graphics.json`. The pinned manifest supplies the SHA-256 of `g31-runtime-aarch64.tar`. An absolute `file:///` URL works for a local package. An HTTPS directory can supply the same pair. Save the pin with the candidate build record.

```bash
# Set G31_MANIFEST_SHA256 to the digest of the reviewed candidate.
g31=(
  --config=rk3326
  --repo_env=G31_DIST_URL=file:///absolute/path/to/dist
  --repo_env=G31_MANIFEST_SHA256="${G31_MANIFEST_SHA256:?missing candidate pin}"
)
bazel test "${g31[@]}" --test_output=errors //runtime:g31_dev_package_test
bazel build "${g31[@]}" //runtime:gizlet-runtime-1-g31-dev
bazel test "${g31[@]}" --test_output=errors //runtime:g31_dev_test //runtime:gizlet_run_test
```

The first test checks the package without building Runtime 1. It rejects a mismatched pin, a damaged archive, an inconsistent file digest and an incorrect ELF build ID. The build validates the complete set of regular files, AArch64 shared objects, exported symbols, dependencies and loader manifests. It installs the four base libraries and their loader manifests, then places the notice and the original `graphics.json` under `share/doc/g31/` before deriving `runtime-id`. The GLX vendor library belongs to the matching Weston extension. The image test checks the installed bytes and the actual mapped library paths. The development build of `gizlet-run` uses only the EGL and Vulkan manifests belonging to its own runtime directory and rejects missing components.

The output `bazel-bin/runtime/gizlet-runtime-1-g31-dev.sqfs` is a manual, test-only artifact for isolated integration tests. Keep it out of card images, runtime reload and OTA. The driver is unqualified. A successful loader test establishes neither hardware rendering nor API conformance. The ordinary `//runtime:gizlet-runtime-1` target continues to use Mesa independently of both repository settings.

In the G31 development image, normal launches clear software-renderer and
version overrides and reject inherited preloads. Set `G31_DIAGNOSTIC=1`
only for an isolated diagnostic run. This preserves explicit EGL and Vulkan
loader choices and emits a diagnostic message. Exclude those results from
qualification even if the application starts successfully.

The [private trial Launcher](../launcher/README.md#testing-the-g31-trial-launcher)
uses the same manifest pin. Its DRM observation interface is compiled only
into its static raylib archive. Standalone reload rejects this development
image. An ordinary Mesa Launcher cannot confirm a G31 trial.

### Testing the G31 application SDK

The SDK and Runtime 1 have independent, manual Bazel targets. Use the
same `g31` settings and reviewed manifest pin as above. The SDK target
fetches only `graphics.json` and `g31-sdk-aarch64.tar`. Building the
development runtime alone still requires only its runtime archive and
the manifest.

```bash
bazel build "${g31[@]}" //runtime:g31_dev_sdk
bazel test "${g31[@]}" --test_output=errors //runtime:g31_dev_sdk_test
```

The build checks both digests, each member’s name, type, permissions and
hash, the public header and license locks, all seven pkg-config modules
and the GNU ld scripts for the public SONAMEs. The test compiles the C
examples in syntax-only mode, validates the `.pc` files and checks that
modified packages are rejected. It runs no graphics code.

Extract `bazel-bin/runtime/g31-sdk-aarch64.tar` into a new private build
prefix and follow its `README.md`. The target sysroot supplies the public
loaders, `GL/gl.h`, `GL/glx.h` and X11. The SDK’s `lib/*.so` files are
linker inputs. Keep them out of `LD_LIBRARY_PATH`, system directories,
the runtime image and OTA payloads. `cargo xtask probe-sdk` in the
matching G31 checkout performs the separate application linkage check.

### Experimental G31 probes

The development image also builds `gizlet-gl-info --g31-render` and
`gizlet-vk-info --g31-compute`. Launch each through that image's
`bin/gizlet-run`. Both check the embedded SHA-256 pins and the actual
mapped library paths and inodes. Ordinary success requires the target API
version, GPU work and verified readback. An absent node or mismatched
payload cannot succeed. Running either tool without options retains its
ordinary information mode.

The Vulkan check loads the public Vulkan loader, selects the G31 integrated
GPU, executes [the scalar probe](g31_compute.comp) with two push constants,
waits for its fence and verifies the output word at byte offset 256. All
508 surrounding bytes must retain their initial value. The checked-in
[shader words](g31_compute_words.h) were generated using glslang 16.7.0 and
validated with `spirv-val --target-env vulkan1.1`. The Vulkan types come
from the pinned SDL2 archive's Khronos headers.

An explicit diagnostic run uses `G31_DIAGNOSTIC=1` and the additional
`--diagnostic` argument. Supply `G31_RENDER_NODE` for the Vulkan ICD. This
mode still requires a real GPU submission and a correct result. Its success
line is labeled diagnostic and cannot satisfy the ordinary check. The
isolated build VM exercises only the negative cases.

## Graphics probe

```sh
/data/device/runtime/1/bin/gizlet-run /data/device/runtime/1/bin/gizlet-gl-info
PAN_I_WANT_A_BROKEN_VULKAN_DRIVER=1 /data/device/runtime/1/bin/gizlet-run /data/device/runtime/1/bin/gizlet-vk-info
```

`gizlet-gl-info` requests an OpenGL ES 3.0 context: the R36S reports `Mali-G31 (Panfrost)` on `/dev/dri/renderD128`, while QEMU reports `llvmpipe` on EGL’s surfaceless platform. `gizlet-vk-info` enumerates Vulkan physical devices via `VK_DRIVER_FILES`: QEMU reports Lavapipe (`llvmpipe`), while R36S with `PAN_I_WANT_A_BROKEN_VULKAN_DRIVER=1` exposes `Mali-G31` via PanVK alongside Lavapipe. [Build](build_runtime.sh) · [GL Probe](gl-info.c) · [Vulkan Probe](vk-info.c)

```sh
bazel build --config=rk3326 //runtime:raylib //runtime:raylib62 //runtime:gizlet-runtime-1
```
