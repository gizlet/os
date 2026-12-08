# Add an R36 model

1. Copy `template/` to `variables/<model>/`. Set `name` in `variant.bzl` to the directory name. In `detect`, declare the U-Boot environment values observed on a cold boot (`hwrev`, `dtb_name`, `gizlet_emmc`, or any combination). All declared values must match. Set the root partition that belongs to TF1 and give the DTB a distinct filename.
2. Populate `board.dts` with the model's verified compatible string, wiring and peripherals. List the upstream board includes in `bases`. Keep `<model>-panel.dtsi` next to `board.dts` and use its filename in both `#include` and `panels`. Put model-specific kernel patches in `patches`. All profiles use one compiled kernel.
3. For each supported expansion or internal disk, add a `.rules` file here and list it in `disk_rules`. Match the model compatible string and the observed controller. Set `ENV{R36_DISK_ROLE}` to `tf2` for the expansion card or `emmc` for read-only internal partitions, then request `r36-disk@%k.service`. An empty list installs no disk rules for this model. [R36MAX2 example](../r36-max2/90-r36-max2-disks.rules)
4. Extend `verify.py` with assertions against the compiled device tree. Export `check(dtb, fdt, check_device_tree)`. The image test calls this function on the DTB extracted from the finished TF1 image.
5. Load the profile in `../registry.bzl` and add it to `VARIANTS`. U-Boot tries the profiles in list order and selects the first match whose DTB exists. If none matches, or the card carries the fallback override file, it uses the first profile. The build generates the boot selector, FAT file list and kernel DTB targets from this registry.

Run `bazel test --config=r36 //boards/gameconsole/r36:storage_test //targets/sd_image/gameconsole/r36:image_test //targets/sd_image/gameconsole/r36:rootfs_test` and verify the selected DTB in `uboot.log` on the handheld.

For board-specific drivers, map each local source file to its kernel source-tree location in `builtin_sources`. The optional `files` and `executables` dictionaries map files from the variant directory to their installation paths in the root filesystem.
