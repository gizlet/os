# SoC image rules

These rules build ARM64 Linux kernels, SoC-specific bootloaders, and raw SD card images inside the pinned libkrun / Linux-namespace build root, plus the shared card, rootfs, and QEMU test macros under `tests/`. They are derived from GizOS commit `0ac3bfdc2bafa78bfc89965931b5ce22faeff795` under Apache-2.0 (see [LICENSE](LICENSE)) and generalized so multiple SoC families under `soc/<vendor>/<soc>/` share one kernel, image, and verification pipeline.

| Rule | Inputs | Outputs |
| --- | --- | --- |
| `patched_archive` | Single-root source archive, ordered `patches`, optional `patch_fuzz` | Deterministic `.tar.gz` preserving the top-level directory, plus `PatchedArchiveInfo` |
| `soc_linux_kernel` | Single-root Linux archive, ordered `patches`, `config`, Kbuild `dtb_target`, optional `dts_files`, `dts_dirs`, `builtin_sources`, and out-of-tree modules | `image`, `dtb`, `extra_dtbs`, `modules_tar` |
| `rockchip_legacy_uboot` | Single-root U-Boot archive, ordered `patches`, `<board>_defconfig`, DDR init, miniloader, BL31 ELF, `trust_ini`, optional `trust_checksum`, boot command, script title, `mkimage_soc`, and `load_address` | `idbloader`, `uboot`, `trust`, `script` |
| `soc_sd_image` | genimage `layout`, `layout_image` entry name, and a label-to-input-path map | `out`, the raw card image |

Every rule takes `source_date_epoch`. Patches apply with GNU `patch -p1` in list order, with zero fuzz unless the target sets `patch_fuzz`. Kernel builds fail when a requested `CONFIG_…=…` setting does not survive `olddefconfig`. Destination paths must be unique and stay inside their staging tree.

```sh
bazel test //devops/bazel/soc:runner_test
```
