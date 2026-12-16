# Allwinner H700 (`soc/allwinner/h700`)

Gizlet OS SoC target for Allwinner H700 (`sun50i-h616` family, quad Cortex-A53, Mali-G31 MP2 with upstream Panfrost) handhelds, covering the Anbernic RG35XX / RG40XX / RG34XX / RG28XX / RG CubeXX line.

## Boot & Storage Layout

- Boots exclusively from the TF1 microSD card (`mmc0`, Allwinner BootROM 8 KiB SPL offset). Internal storage (if present) is never modified.
- Bootloader chain: upstream Arm Trusted Firmware-A `v2.16.0` (`PLAT=sun50i_h616`) embedded into mainline U-Boot `v2026.10` (`u-boot-sunxi-with-spl.bin`).
- Kernel: mainline Linux 7.1.2 with the ROCKNIX H700 patch set, built-in MIPI-DPI-SPI `.panel` initialisers, `rocknix-singleadc-joypad`, shared `sun4i-usb-phy-role-switch.patch` (with per-board `gizlet-usb-ports` explicit `disabled`/`host`/`device` modes + `usb-role-switch` managed by `gizlet-usb-mode`), and out-of-tree USB Wi-Fi drivers (`aic8800dc`, `esp-hosted`).
- Default fallback DTB is `sun50i-h700-anbernic-rg35xx-plus.dtb`; place an empty `force-<dtb-stem>` file on `GIZLETBOOT` to select another H700 model or panel revision (see [`boards/registry.bzl`](boards/registry.bzl)).
- Build & test:
  ```bash
  bazel build --config=h700 //targets/sd_image/soc/allwinner/h700:gizlet-os-h700
  bazel test --config=h700 //targets/sd_image/soc/allwinner/h700:image_test \
    //targets/sd_image/soc/allwinner/h700:rootfs_test \
    //targets/sd_image/soc/allwinner/h700:boot_test
  ```
