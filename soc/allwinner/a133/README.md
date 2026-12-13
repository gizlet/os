# Allwinner A133 / A133P (`soc/allwinner/a133`)

Gizlet OS SoC target for Allwinner A133 / A133P (`sun50i-a100` family, quad Cortex-A53, PowerVR GE8300 / Rogue BVNC `22.102.54.38`) handhelds, initially targeting the TRIMUI Brick Pro (`TG4040`).

## Boot & GPU Stack

- Boots exclusively from the external TF microSD card (`mmc0`, Allwinner BootROM 8 KiB SPL offset); internal eMMC (`mmc2`) is mounted read-only under `/media/emmc/` and is never written to.
- Bootloader chain: upstream Arm Trusted Firmware-A `v2.16.0` (`PLAT=sun50i_a133`) embedded into mainline U-Boot `v2026.10` (`u-boot-sunxi-with-spl.bin`, using Brick Pro's extracted 672 MHz LPDDR3 parameters with `CONFIG_SUNXI_NO_PMIC=y` so the AXP2202 OTP rails are untouched).
- GPU stack (Plan A — 100% open-source mainline):
  - Kernel: Linux 7.1.2 `drivers/gpu/drm/imagination` (`powervr.ko`, `exp_hw_support=1`) with a small patch allowing optional `power-domains`.
  - Firmware: Imagination's published `powervr/rogue_22.102.54.38_v1.fw` (and sibling `22.67.54.30` / `22.68.54.30` firmwares under `LICENSE.powervr`).
  - Userspace (shared Runtime 1): Mesa 26.2 `powervr_mesa` Vulkan ICD + Zink (`PVR_I_WANT_A_BROKEN_VULKAN_DRIVER=1` configured via `/etc/environment.d/60-gizlet-powervr.conf`).
- Build & test:
  ```bash
  bazel build --config=a133 //targets/sd_image/soc/allwinner/a133:gizlet-os-a133
  bazel test --config=a133 //targets/sd_image/soc/allwinner/a133:image_test \
    //targets/sd_image/soc/allwinner/a133:rootfs_test \
    //targets/sd_image/soc/allwinner/a133:boot_test
  ```
