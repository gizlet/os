# Rockchip RK3566 (`soc/rockchip/rk3566`)

Gizlet OS SoC target for Rockchip RK3566 (quad Cortex-A55, Mali-G52 MP2 with upstream Panfrost) handhelds, covering the Anbernic RG353 family (`RG353V`, `RG353VS`, `RG353M`, `RG353P`, `RG353PS`).

> **Experimental / community-tested support:** These board profiles are assembled from upstream Linux 7.1.2, mainline U-Boot `v2026.10`, and ROCKNIX RK3566 patches and use manual board selection (`dtbs/selection.txt`, no auto-detection). Hardware verification feedback is tracked in [#273](https://github.com/gizlet/os/issues/273).

## Boot & Storage Layout

- Boots exclusively from the TF1 microSD card (`sdmmc0` / `fe2b0000.mmc`, Rockchip BootROM 32 KiB / sector 64 offset). Internal eMMC (on RG353V / M / P running stock Android) is never modified and is mounted read-only under `/media/emmc/pN`. Both TF1 (`sdmmc0`) and TF2 (`sdmmc1`) stay at 3.3 V 50 MHz High-Speed (`no-1-8-v`) so cards on the always-on `vcc_3v3` rail never latch at 1.8 V across warm reboots, with `LDO_REG5` (`vccio_sd` / `VCCIO3`) and `LDO_REG8` (`vcc1v8_dvp` / `VCCIO4`) symmetrically locked to 3.3 V. `VCCIO6` (`sdmmc2m0` Wi-Fi + `uart1m1` BT) is bound to the fixed 1.8 V `LDO_REG7` (`vcc_1v8`) matching physical RG353 wiring and Anbernic's BSP 4.19 DTS, isolating Wi-Fi from TF2 voltage transitions, while `&sdmmc2` retains upstream `sd-uhs-sdr50` for CMD19 sample-phase tuning at 50 MHz.
- Bootloader chain: pinned Rockchip `rkbin` DDR TPL (`rk3566_ddr_1056MHz_v1.26.bin`) + BL31 (`rk3568_bl31_v1.46.elf`) embedded into mainline U-Boot `v2026.10` (`anbernic_rgxx3_rk3566_defconfig` -> `u-boot-rockchip.bin` + `boot.scr`, with `rgxx3-fix-null-board-name.patch`). U-Boot's `ft_board_setup()` probes the MIPI DSI panel ID at boot and switches `/dsi@fe060000/panel@0` automatically between v1 (`newvision,nv3051d`) and v2 (`anbernic,rg353v-panel-v2` / `panel-sitronix-st7703`).
- Kernel: mainline Linux 7.1.2 with upstream `rk3566-anbernic-rg353*.dts` wrapped by `gizlet-rg353-common.dtsi` (unified `rocknix-singleadc-joypad` with 16 GPIO buttons + 4-channel analog mux sticks + PWM5 rumble + `BTN_MODE` redirect from `adc-keys`, linear PWM backlight curve, RK817 PMIC/charger/sound with shared [low-voltage convergence](../../../third_party/linux/patches/rockchip/rk817-low-voltage-soc.patch) and [bidirectional OCV calibration](../../../third_party/linux/patches/rockchip/rk817-charger-dc-det-and-calibration.patch), RTL8821CS SDIO Wi-Fi + UART1 Bluetooth with shared H5 init-sync controller reset/retry and sleepable `rtw88` H2C polling, CST340 touchscreen, Panfrost devfreq thermal cooling, and explicit `/gizlet-usb-ports`), plus out-of-tree USB Wi-Fi drivers (`aic8800dc`, `esp-hosted`).
- Audio jack routing: `gizlet-audio-jack` routes `rk817_int` (RG353V / VS) via `Playback Mux` (`HP`/`SPK`) and `rk817_ext` (RG353M / P / PS) via `Playback Mux=HP` + `Internal Speakers` external amplifier switch.
- Default DTB is `dtbs/rg353v.dtb`; write the target DTB filename to `dtbs/selection.txt` on `GIZLETBOOT` (listed in `dtbs/boards.json`, with legacy `force-<dtb-stem>` root files still accepted for compatibility) to select another RG353 model (see [`boards/registry.bzl`](boards/registry.bzl)).
- Build & test:
  ```bash
  bazel build --config=rk3566 //targets/sd_image/soc/rockchip/rk3566:gizlet-os-rk3566
  bazel test --config=rk3566 //targets/sd_image/soc/rockchip/rk3566:image_test \
    //targets/sd_image/soc/rockchip/rk3566:rootfs_test \
    //targets/sd_image/soc/rockchip/rk3566:boot_test
  ```
