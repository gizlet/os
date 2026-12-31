# Mesa for the RK3326 Mali-G31

[Runtime 1](../../runtime/README.md#mali-g31-graphics) uses [Mesa 26.3.2](repositories.bzl) with Gizlet’s port of the RK3326 Panfrost optimizations. Its EGL and GLX vendor libraries, GBM, DRI entry points and Gallium share one build with support for direct KMS, X11, Wayland and surfaceless contexts. Panfrost handles the GPU and llvmpipe handles software GL. Westonpack can still request llvmpipe or Zink. Vulkan uses the existing Debian ICDs.

## Build and compare

The Runtime shared by card and OTA uses Cortex-A35 tuning and full `-O3`. It checks the last optimization flag on every Mesa C and C++ compile command.

```sh
bazel build --config=rk3326 //runtime:gizlet-runtime-1
bazel test --config=rk3326 //runtime:gizlet_run_test //runtime:g31_runtime_test //third_party/mesa:glthread_test
```

Use `bazel-bin/runtime/gizlet-runtime-1.sqfs` with the [local activation procedure](../../runtime/README.md#activating-a-new-build). Restart the launcher before testing apps. Set `rt` to the selected runtime’s mounted directory.

```sh
"$rt/bin/gizlet-run" "$rt/bin/gizlet-gl-info"
mesa_glthread=false "$rt/bin/gizlet-run" "$rt/bin/gizlet-gl-info"
LIBGL_ALWAYS_SOFTWARE=1 "$rt/bin/gizlet-run" "$rt/bin/gizlet-gl-info"
```

The G31 image replaces the Debian GL libraries at their standard paths. The default applies to the launcher and to direct users of `lib/` and `lib/gbm/`. PortMaster mounts the selected runtime at `/data/device/runtime/1`. Mesa can read its profiles there even when a port provides no `DRIRC_CONFIGDIR`. Native launches point that variable at the selected runtime’s `share/drirc.d`. Check loaded paths for `libgallium-26.3.2.so`. An application that bundles its own graphics libraries may bypass Runtime 1.

A passing render-node probe does not test the display controller. Before activation, exercise a GBM window on the Rockchip KMS device with the same ES3, ARGB8888 and 24-bit depth requirements as raylib. Count and retrieve configs with the same EGL attributes. A null filter implicitly requests ES1 and can return zero valid configs on an ES3-capable stack.

## Patch guide

Bazel fetches the [official Mesa release](https://docs.mesa3d.org/relnotes/26.3.2.html) as `@mesa` and verifies its SHA-256. The [19 Zenith Panfrost patches](patches/zenith), [18 PowerVR GE8300 patches](patches/powervr), and [2 Panfrost/Bifrost compiler patches](patches/panfrost) live in this repository. The build applies each series once, in numeric order, with zero fuzz.

The Panfrost/Bifrost compiler series ([patches/panfrost/CREDITS.md](patches/panfrost/CREDITS.md)) fixes upstream Mesa 26.3.2 Bifrost LCRA register-allocator scalability bugs that caused 29–69 second single-thread compile stalls on large GLES3 shaders (such as Godot 4's lighting/shadow ubershaders): `001` backports upstream Mesa MR !46781 (`578230f6`) to store spilled PHI results directly along incoming edges (with parallel-copy overlap preloading), eliminating cross-predecessor interference unions; `002` replaces `bi_mark_interference()`'s `O(I × N)` dense scan with an exact `O(1)` sparse live set, computes `lcra_solve()` in a single bit-parallel 64-bit pass, and reuses a `memcmp` scratch buffer in `bi_compute_liveness_ra()`.

The PowerVR series combines the MIT-licensed Mesa patches `001`–`010` from [leow149/trimui-a133-mainline-port](https://github.com/leow149/trimui-a133-mainline-port) with Gizlet's PowerVR/Zink performance patches `011`–`018` (see [patches/powervr/CREDITS.md](patches/powervr/CREDITS.md)) to enable Series 8XE GE8300 (SPF v1) rendering, transfer queue blits, WSI presentation sync, UBO/constant shared-register preloading, PCO instruction-level/dual-issue optimizations, BO/VMA/SPM scratch caching, and renderpass-preserving dynamic VBO updates.

The local series adapts the [Mesa 26.0.4 work by zenmode-adri](https://github.com/zenmode-adri/Zenith/tree/c8f9cd83d426ecceffcd4033e863d882e74f09a8/projects/ROCKNIX/packages/graphics/mesa/patches/RK3326) for Mesa 26.3.2. [Arch R’s threading changes](https://github.com/archr-linux/Arch-R/commit/28d56fbc5ea13adaa9e92b2cb30770698b8edeb3) informed the GL worker support. Zenith’s [application settings](patches/zenith/01-zenith-panfrost.conf) and [credits](patches/zenith/CREDITS.md) remain unchanged. The Vulkan driver stays on the standard runtime stack. This build excludes the separate PanVK patch 020.

[Zenith’s measurements](https://github.com/zenmode-adri/Zenith/blob/c8f9cd83d426ecceffcd4033e863d882e74f09a8/docs/PANFROST-STUDY.md) describe their firmware and compiler profile. Gizlet uses its own GBM/KMS and GLVND build. The G31 stack requests GLThread by default for OpenGL and GLES applications. Mesa reads the files in `share/drirc.d` in this order.

1. [Gizlet’s default](../../runtime/g31/00-gizlet-g31.conf) requests threaded dispatch, including on the four Cortex-A35 cores.
2. `00-mesa-defaults.conf` applies Mesa’s application workarounds. For example, `pol.exe` disables the worker.
3. [Zenith’s original profiles](patches/zenith/01-zenith-panfrost.conf) request threaded dispatch for RetroArch and PPSSPP and adjust the copy-image extensions for PPSSPP.

Leave `mesa_glthread` unset to follow those profiles. Set `mesa_glthread=false` for one launch to diagnose stalls or rendering issues. Explicit `true` also overrides application exclusions. The driver can still refuse threaded dispatch if thread safety requirements are unmet. Profiles that force synchronized buffer maps (such as RAGE) always run without the worker.

| Patches | Behavior | Comparison switches |
| --- | --- | --- |
| 001–002 | Separate G31 batch buffers and retain eligible private mappings up to 256 KiB each and 4 MiB idle per device. Skip both madvise calls only for those resident mappings. Keep GPU waits and require a successful retention check for reclaimable objects. | `PAN_BO_KEEP_MAX=0 PAN_BO_MADVISE=1 PAN_KERNEL_LABELS=1` |
| 003 | Mirror eligible index buffers up to 16 MiB each. Protect index lookups and invalidate the cache on CPU and GPU writes. | `PAN_NO_INDEX_SHADOW=1` |
| 004–005, 016 | Advertise thread-safe uploads and avoid context allocations or storage replacement for threaded unsynchronized buffer maps. Patch 016 supplies the compiler option mask. The runtime owns the GLThread default. | `mesa_glthread=false` disables dispatch. `PAN_GLTHREAD=false` withdraws the driver capability. |
| 006–007 | NEON index scans and last-buffer caching stay disabled by default. | `PAN_OPT=264120` adds bits 8 and 16 to the default mask. |
| 008, 013, 015, 019 | Specialize shaders for uniforms and branches, keep variant addresses stable, and retain the correct linkage descriptors until the batch completes. | `PAN_OPT=1952` drops uniform-root specialization. Linkage checks remain active. |
| 009–012 | Fold half-precision conversions and tune Bifrost instruction scheduling. | Clear bits 128, 256, 512 and 1024 of `PAN_OPT`. |
| 014 | Use three swap fences, potentially adding up to two frames of input delay. | `PAN_THROTTLE_DEPTH=1` |
| 017 | Reuse a single read-only staging texture per context for eligible 64 KiB to 4 MiB transfers. Fall back on an unavailable DMA heap, sync error or failed submission. | `PAN_RB_CACHED=0` |
| 018 | Limit tile checksums to buffers intended for display or sharing. | `PAN_CRC_ALL=1` |

The default `PAN_OPT` is 264096. Use an earlier runtime image for a Debian comparison. Inspect the source and recheck the switches when rebasing the local series.

## Profile-guided builds

PGO needs counters generated by the same sources, compiler and object layout. Keep them local. Start with an empty writable directory on the device, launch the training application and exit normally so GCC can flush its counters.

```sh
bazel build --config=rk3326 --define=gizlet_g31_pgo=generate //runtime:gizlet-runtime-1
```

After activating the training runtime, run representative scenes on the handheld. In the build VM the original object paths start with `/tmp/build/`, so strip two path components.

```sh
GCOV_PREFIX="$counters" GCOV_PREFIX_STRIP=2 "$rt/bin/gizlet-run" "$app"
```

Copy the resulting `src/` tree into the ignored `third_party/mesa/pgo/` directory. The build requires the Panfrost shader counters and rejects control-flow mismatches. Unexercised files may produce GCC missing-profile warnings.

```sh
bazel build --config=rk3326 --define=gizlet_g31_pgo=use //runtime:gizlet-runtime-1
```

For a separate LTO experiment add `--define=gizlet_g31_lto=1`. This explicitly enables Mesa’s unsupported `allow-broken-lto` setting. Regenerate PGO data after changing Mesa versions. PGO and LTO are both off in the ordinary O3 artifact. No training data from another firmware is shipped.

## Initial card image

This test writes the full O3 runtime into the initial 128 MiB ext4 layout, reads the bytes back and checks the filesystem.

```sh
bazel test --config=rk3326 //runtime:g31_image_test
```

## Validation and maintenance

The no-op DRM test checks GBM window configs and the X11 and Wayland EGL client extensions, submits indexed draws, switches uniforms, checks GL errors and verifies the worker thread with and without overrides. The shim executes no GPU instructions and stays out of the runtime.

### Distinguishing GL dispatch from thermal throttling

1. Use the same G31 runtime, executable, save, camera path, display mode and frame cap. Start a fresh process for each run. Alternate `mesa_glthread=false` and `mesa_glthread=true`, then repeat in reverse order at similar starting temperatures. Also check the default with the variable unset.
2. Check `/proc/<pid>/maps` for the selected Gallium library and `/proc/<pid>/task/*/comm` for the GL worker (`:gl0`). Sample CPU time on both the submitting thread and the worker. Moving work to a second thread can reduce submitter time without reducing total CPU work.
3. Count changes of the primary KMS plane’s framebuffer ID in four-second windows. Divide total changes by total sampled seconds. Exclude the first partial interval of each window when computing frame-time percentiles. Report long intervals separately and mark loading or saving. Polling can miss rapid flips.
4. Record CPU and GPU temperatures, cooling states, GPU frequency and the CPU policy ceiling. For each window, compute mean CPU MHz from `policy0/stats/time_in_state` deltas, weighting each frequency by its residency. A sampled ceiling only bounds the frequency at that instant. Leave the board’s governor and thermal limits in place.

Compare full runs first, then check whether the result holds in overlapping frequency ranges. Similar mean clocks alone cannot account for scene complexity, GPU stalls or scheduling delays. Check reference images, input latency, low-memory recovery, GPU faults and repeated exits. Include apps with shared contexts and large texture readbacks.

### Build maintenance

Regenerate the isolated forky build root lock with `python3 -I devops/bazel/debian/update_lock.py third_party/mesa/packages.json`. Keep the Mesa pin aligned with the patch series and Gallium version checks. The build root uses the same snapshot and LLVM major as Runtime 1 so llvmpipe and Lavapipe share one LLVM library. The driver credits and Mesa license files are installed in `share/doc/mesa-g31` alongside Debian’s separate Mesa notices.
