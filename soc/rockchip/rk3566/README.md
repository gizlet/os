# Rockchip RK3566 (`soc/rockchip/rk3566`)

Gizlet OS SoC target for Rockchip RK3566 (quad Cortex-A55, Mali-G52 MP2 with upstream Panfrost) handhelds, covering the Anbernic RG353 family (`RG353V`, `RG353VS`, `RG353M`, `RG353P`, `RG353PS`).

> **Experimental / community-tested support:** These board profiles are assembled from upstream Linux 7.1.2, mainline U-Boot `v2026.10`, and ROCKNIX RK3566 patches and use manual board selection (`dtbs/selection.txt`, no auto-detection). Hardware verification feedback is tracked in [#273](https://github.com/gizlet/os/issues/273).

## Hardware OSD Overlay

The RK3566 kernel applies [`rockchip-vop2-gizlet-osd.patch`](../../../third_party/linux/patches/rk3566/rockchip-vop2-gizlet-osd.patch) to expose a root-only (`0600`) `/dev/gizlet-osd` miscdevice using the same ABI as RK3326 and H700 (two mmap'ed premultiplied `DRM_FORMAT_ARGB8888` buffers and the same `GET_INFO`/`COMMIT` ioctls), so the Launcher, FN system menu, volume capsule, launch animation, and hardware `store.install` confirmation bar work unchanged.

Because RK3566's `Smart1`/`Esmart1`/`Cluster1` are hardware mirror windows without independent framebuffers, the driver dynamically borrows the inactive video port's linear primary window whenever exactly one VP is active (`Smart0` for active `vp1` DSI using `Esmart0`, or `Esmart0` for active `vp0` HDMI using `Smart0`; on single-VP RK3566 boards, the unused linear window is statically reserved out of DRM overlay planes). HDMI hotplug and display switching cleanly disable and unbind the borrowed window, restore `OVL_PORT_SEL`, and replay the last committed OSD on the newly active VP without modifying the device tree; if zero or two VPs are active simultaneously, the OSD stays unbound rather than preempting a live DRM plane. Normal show/hide cycles on the same active VP keep `OVL_PORT_SEL` parked to avoid per-hide port-mux spin-waits, no-op DRM commits preserve `LAYERSEL_REGDONE_SEL` so high-frame-rate apps cannot drop pending OSD layer updates, and commits synchronize on the exact latching vsync via a per-VP `event_lock` generation handshake.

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
