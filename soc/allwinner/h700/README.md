# Allwinner H700 (`soc/allwinner/h700`)

Gizlet OS SoC target for Allwinner H700 (`sun50i-h616` family, quad Cortex-A53, Mali-G31 MP2 with upstream Panfrost) handhelds, covering the Anbernic RG35XX / RG40XX / RG34XX / RG28XX / RG CubeXX line.

## Boot & Storage Layout

- Boots exclusively from the TF1 microSD card (`mmc0`, Allwinner BootROM 8 KiB SPL offset). Internal storage (if present) is never modified.
- Bootloader chain: upstream Arm Trusted Firmware-A `v2.16.0` (`PLAT=sun50i_h616`) embedded into mainline U-Boot `v2026.10` (`u-boot-sunxi-with-spl.bin` with MBR disk signature `0x48373030` / `PARTUUID=48373030-02` for LPDDR4 revisions in `gizlet-os-h700`, and `u-boot-sunxi-with-spl-lpddr3.bin` with MBR disk signature `0x48373033` / `PARTUUID=48373033-02` for 2025/2026 LPDDR3 revisions in `gizlet-os-h700-lpddr3`; both share the same kernel, DTBs, rootfs and runtime).
- Kernel: mainline Linux 7.1.2 with the ROCKNIX H700 patch set, real-hardware bring-up fixes (`sun50i-h616.dtsi` `sram_c` section for DE33 display bring-up, PA2/PA3 X/Y face-button alignment, 1.1 V–1.2 V `vdd-dram` range, 0 dB `Line Out` probe default paired with per-board `/gizlet-audio` defaults and `10-gizlet-sun4i.conf` so Debian's generic `alsactl init` does not attenuate `Line Out` back to `17/31`, with `RG40XX H` trimmed to `28/31` clean speaker default / `31/31` headphones, backported upstream `allwinner,sun50i-h616-uart` setup with 256-byte FIFOs, `UART_CAP_AFE`, `SKIP_SET_RATE`, PIO-only transfers, and `bias-pull-up` on `uart1` pins, `rtw88` deep-PS disable, sleepable `rtw88` H2C polling, `hci_h5` probe sync serialization / reset-retry / shutdown reset, and `softdep rtw88_8821cs pre: hci_uart` to stabilize RTL8821CS BT/Wi-Fi bring-up), built-in mainline `sunxi-cedrus` stateless V4L2 hardware video decoder (`allwinner,sun50i-h616-video-engine` with upstream 256-bit DDR mode for bit-exact H.264/H.265/VP8/MPEG-2 decode into linear `NV12` DMA-BUF consumed by Runtime 1's GStreamer `v4l2codecs`) behind `sun50i-iommu` (shared across VE masters 3/2 and DE33 `planes@100000` master 0), kernel-private DE33 `/dev/gizlet-osd` hardware overlay (`h700-sun4i-gizlet-osd.patch` reserving mixer 0 UI channel 7 for volume OSD, FN system menu, and background audio), built-in MIPI-DPI-SPI `.panel` initialisers, `rocknix-singleadc-joypad`, shared `s2idle-freeze-tick-without-cpuidle.patch` (freezes local ticks and `CLOCK_MONOTONIC` during `s2idle` when no cpuidle driver is registered) and `sun4i-usb-phy-role-switch.patch` (with per-board `gizlet-usb-ports` explicit `disabled`/`host`/`device` modes + `usb-role-switch` managed by `gizlet-usb-mode`), joystick RGB MCU support (`leds-anbernic-h700` UART5 `serdev` multicolor LED driver exposing `/sys/class/leds/rgb:gamepad-{left,right}` on RG40XX H / RG CubeXX and `/sys/class/leds/rgb:gamepad` on RG40XX V, plus root-only `effect`/`effect_speed` sysfs controls), and out-of-tree USB Wi-Fi drivers (`aic8800dc`, `esp-hosted`).
- Default DTB is `dtbs/sun50i-h700-anbernic-rg35xx-plus.dtb`; write the target DTB filename to `dtbs/selection.txt` on `GIZLETBOOT` (listed in `dtbs/boards.json`, with legacy `force-<dtb-stem>` root files still accepted for compatibility) to select another H700 model or panel revision (see [`boards/registry.bzl`](boards/registry.bzl)).
- Build & test:
  ```bash
  bazel build --config=h700 //targets/sd_image/soc/allwinner/h700:gizlet-os-h700 \
    //targets/sd_image/soc/allwinner/h700:gizlet-os-h700-lpddr3
  bazel test --config=h700 //targets/sd_image/soc/allwinner/h700:image_test \
    //targets/sd_image/soc/allwinner/h700:image_lpddr3_test \
    //targets/sd_image/soc/allwinner/h700:rootfs_test \
    //targets/sd_image/soc/allwinner/h700:boot_test
  ```
