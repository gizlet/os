# PowerVR GE8300 Mesa patches — credits and license

The 10 patches in this directory (`001`–`010`) are taken from
[leow149/trimui-a133-mainline-port](https://github.com/leow149/trimui-a133-mainline-port)
(`patches/mesa/0001`–`0010`), where Mesa patches are licensed under the
MIT license (matching upstream Mesa).

They bring up PowerVR Rogue GE8300 (Series 8XE, BVNC `22.102.54.38`) on
Mesa's open-source `imagination` Vulkan driver (`pvr`/`pco`) and Zink:

- `001` — SPF v1 single-macrotile layout and tile count alignment
- `002` — 16-pixel units for `TA_STATE_TERMINATE` clip on 16×16 tile cores
- `003` — F32 background depth encoding on SPF v1 cores
- `004` — Wait on parked stage waits when signalling empty/WSI submissions
- `005` — Cache dynamic rendering setup (load ops, EOT programs, RT datasets)
- `006` — Software fallback for 2D twiddled RGBA8/32-bit `imageStore()` on GE8300
- `007` — Advertise `VK_FORMAT_FEATURE_2_SAMPLED_IMAGE_FILTER_LINEAR_BIT` for linear 2D images
- `008` — GE8300 fragment throughput (HSR, null descriptors, hide CWE, `pco_shrink_vecs`)
- `009` — SPF v1 `FAST_2D` transfer queue control stream and primitive blocks
- `010` — Disable ISP tag write for opaque objects that write no colour

Additional MIT-licensed Gizlet patches (`011`–`012`) address PowerVR/Zink
performance bottlenecks measured on TRIMUI Brick Pro:

- `011` — Fix `pco_nir_lower_null_descriptors` vs `nir_lower_robust_access` ordering and preload small constant-offset UBO slices into USC shared registers via PDS `DOUTD`
- `012` — Raise Zink's `u_threaded_context` `allow_cpu_storage` cap to 512 KiB on PowerVR UMA so partial dynamic VBO updates orphan instead of splitting renderpasses
