# Add an R36 model

1. Copy `template/` to `variables/<model>/`. Set `name` in `variant.bzl` to the directory name. Record the U-Boot `hwrev` from a cold boot and the root partition that belongs to TF1. The registry requires a distinct hardware revision and boot DTB filename for each profile.
2. Populate `board.dts` with the model's verified compatible string, wiring and peripherals. List the upstream board includes in `bases`. Give each panel a distinct filename under `panels/` and use its relative path in both `#include` and `panels`. Put model-specific kernel patches in `patches`. All profiles use one compiled kernel.
3. For each supported expansion or internal disk, add a `.rules` file here and list it in `disk_rules`. Match the model compatible string and the observed controller. Set `ENV{R36_DISK_ROLE}` to `tf2` for the expansion card or `emmc` for read-only internal partitions, then request `r36-disk@%k.service`. An empty list installs no disk rules for this model. [R36MAX2 example](../r36-max2/90-r36-max2-disks.rules)
4. Extend `verify.py` with assertions against the compiled device tree. Export `check(dtb, fdt, check_device_tree)`. The image test calls this function on the DTB extracted from the finished TF1 image.
5. Load the profile in `../registry.bzl` and append it to `VARIANTS`. The first profile is the fallback for an unknown revision, a missing DTB or the fallback override file. The build generates the boot selector, FAT file list and kernel DTB targets from this registry.

Run `bazel test --config=r36 //boards/gameconsole/r36:storage_test //targets/sd_image/gameconsole/r36:image_test //targets/sd_image/gameconsole/r36:rootfs_test` and verify the selected DTB in `uboot.log` on the handheld.
