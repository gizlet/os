# Mali-G31 batch buffer reuse

This optional ARM64 build provides a matched Mesa 26.2.8 EGL vendor library, GBM loader, GBM backend and Gallium driver for direct rendering on the RK3326. It is intended for GLES applications using GBM/KMS. The standard runtime remains the default, including its Wayland, software rendering and Vulkan support.

## Build and select

Build an experimental Runtime 1 with the extra libraries and run the launcher selection test.

```sh
bazel build --config=rk3326 --define=gizlet_g31=1 //runtime:gizlet-runtime-1
bazel test --config=rk3326 //runtime:gizlet_run_test
bazel test --config=rk3326 --define=gizlet_g31=1 //runtime/panfrost:image_test
```

Use the [runtime activation procedure](../README.md#activating-a-new-build) for a persistent installation on a test device. For temporary comparisons, unpack the experimental image into a separate directory and use its own launcher. With the appropriate runtime path, run the same program twice.

```sh
rt=/data/device/runtime/1
GIZLET_PANFROST_G31=0 "$rt/bin/gizlet-run" "$rt/bin/gizlet-gl-info"
GIZLET_PANFROST_G31=1 "$rt/bin/gizlet-run" "$rt/bin/gizlet-gl-info"
```

Only the exact value `1` selects the private libraries. An explicit request fails on a runtime that lacks them. Omit the variable to return to the standard libraries. The selection affects binaries launched directly by this runtime's `gizlet-run`. A container or script that resets the library path can make its own selection. Check the process mappings before attributing timings to a driver.

## What changes

Mesa normally caches GPU buffer objects but unmaps their CPU addresses at the end of a batch. Repeatedly writing the same command buffers then incurs another round of page faults. The patch keeps the existing mapping for private 64 KiB G31 batch buffers. Application resources, shared buffers, executable shaders and GPU-only varying storage are excluded. The existing GPU wait still applies. A kernel refusal or error when restoring a purgeable buffer discards the entry. Eviction and teardown unmap it.

Idle mappings can hold pages until eviction, so a per-device limit of 4 MiB bounds additional retained memory. Active buffers remain subject to normal application demand. The allocation sizes stay unchanged. A driver debug flag disables this optimization.

## Validation

Use the same binary, display mode and scene on both paths. Record the renderer, compare reference images, measure submitting-thread CPU time and minor faults, and check for GPU errors. Include single-draw and pixel-heavy controls alongside workloads with hundreds of draws. Compare a build from the same source without the patch to distinguish the code change from other differences in compiler flags. Mesa's no-op DRM shim can exercise the CPU path but cannot render pixels or predict hardware frame rates.

The GL API, Gallium helpers and Mali-G31 draw path retain speed optimizations. Other targets, including shader compilers and other GPU generations, are optimized for size so both driver sets fit the initial 128 MiB data filesystem.

The driver uses a private Debian trixie build root for the LLVM 19 OpenCL compiler and Meson. Regenerate its package lock with `python3 -I devops/bazel/debian/update_lock.py runtime/panfrost/packages.json` from the repository root. Keep the [Mesa source](../../third_party/mesa/repositories.bzl) in sync with the runtime's Mesa version and copyright file. The extra compiler dependencies and the DRM shim are excluded from the runtime.
