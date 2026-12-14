# Mali-G31 batch buffer reuse

This optional ARM64 build provides a matched Mesa 26.2.8 EGL vendor library, GBM loader, GBM backend and Gallium driver for direct rendering on the RK3326. It is intended for GLES applications using GBM/KMS. The standard runtime remains the default, including its Wayland, software rendering and Vulkan support.

## Full optimization on an expanded card

Build and test a standalone Runtime 1 for local reload on an RK3326 device.

```sh
bazel build --config=rk3326 //runtime:gizlet-runtime-1-g31-o3
bazel test --config=rk3326 //runtime:gizlet_run_test //runtime/panfrost:runtime_o3_test
```

The result is `bazel-bin/runtime/gizlet-runtime-1-g31-o3.sqfs`. Its additional driver set targets Cortex-A35 and uses `-O3` for all Mesa C and C++ compilation units. The build checks the last optimization flag on each compiler command. Only the extra EGL vendor, GBM loader, GBM backend and Gallium libraries are built this way. The Debian stack, kernel, firmware and application binaries are unchanged.

Use the [Runtime 1 activation procedure](../README.md#activating-a-new-build) on a test device with an expanded data partition. The standalone target is independent of the initial card image and signed release workflows.

## Initial card image

To test the smaller driver within the initial 128 MiB data filesystem, use the image profile. It keeps `-O3` on the GL API, Gallium helpers and G31 draw path and optimizes the remaining code for size. Its test writes and reads back the runtime using the initial ext4 layout.

```sh
bazel build --config=rk3326 --define=gizlet_g31=1 //runtime:gizlet-runtime-1
bazel test --config=rk3326 --define=gizlet_g31=1 //runtime/panfrost:image_test
```

## Select the driver

Both profiles put the additional stack under `lib/g31`. To compare it against the normal Mesa stack, point `rt` at the mounted or extracted test runtime and run the same program twice.

```sh
GIZLET_PANFROST_G31=0 "$rt/bin/gizlet-run" "$rt/bin/gizlet-gl-info"
GIZLET_PANFROST_G31=1 "$rt/bin/gizlet-run" "$rt/bin/gizlet-gl-info"
```

Only the exact value `1` enables the additional libraries. An explicit request fails on a runtime that lacks them. Omit the variable to return to the standard libraries. This selection applies to executables launched directly by `gizlet-run`.

PortMaster constructs its own environment. A GBM/KMS port that launches a binary directly can select the shared stack by putting `$GIZLET_RUNTIME_1/lib/g31` first in `LD_LIBRARY_PATH` and setting `GBM_BACKENDS_PATH` to that same directory before exec. An application that puts its own libraries first will continue using them after a runtime reload. Check the process mappings and file hashes to verify which build loaded.

## What changes

Mesa normally caches GPU buffer objects but unmaps their CPU addresses at the end of a batch. Repeatedly writing the same command buffers then incurs another round of page faults. The patch keeps the existing mapping for private 64 KiB G31 batch buffers. Application resources, shared buffers, executable shaders and GPU-only varying storage are excluded. The existing GPU wait still applies. A kernel refusal or error when restoring a purgeable buffer discards the entry. Eviction and teardown unmap it.

Idle mappings can hold pages until eviction, so a per-device limit of 4 MiB bounds additional retained memory. Active buffers remain subject to normal application demand. The allocation sizes stay unchanged. A driver debug flag disables this optimization.

## Validation

Use the same binary, display mode and scene on both paths. Record the renderer, compare reference images, measure submitting-thread CPU time and minor faults, and check for GPU errors. Include single-draw and pixel-heavy controls alongside workloads with hundreds of draws. Compare a build from the same source without the patch to distinguish the code change from other differences in compiler flags. Mesa's no-op DRM shim can exercise the CPU path but cannot render pixels or predict hardware frame rates.

The driver uses a private Debian trixie build root for the LLVM 19 OpenCL compiler and Meson. Regenerate its package lock with `python3 -I devops/bazel/debian/update_lock.py runtime/panfrost/packages.json` from the repository root. Keep the [Mesa source](../../third_party/mesa/repositories.bzl) in sync with the runtime's Mesa version and copyright file. The extra compiler dependencies and the DRM shim are excluded from the runtime.
