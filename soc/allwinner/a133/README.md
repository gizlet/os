# Allwinner A133 / A133P (`soc/allwinner/a133`)

Gizlet OS SoC target for Allwinner A133 / A133P (`sun50i-a100` family, quad Cortex-A53, PowerVR GE8300 / Rogue BVNC `22.102.54.38`) handhelds, initially targeting the TRIMUI Brick Pro (`TG4040`).

## Boot & GPU Stack

- Boots exclusively from the external TF microSD card (`mmc0`, Allwinner BootROM 8 KiB SPL offset); internal eMMC (`mmc2`) is mounted read-only under `/media/emmc/` and is never written to.
- Bootloader chain: upstream Arm Trusted Firmware-A `v2.16.0` (`PLAT=sun50i_a133`) embedded into mainline U-Boot `v2026.10` (`u-boot-sunxi-with-spl.bin`, using Brick Pro's extracted 672 MHz LPDDR3 parameters with `CONFIG_SUNXI_NO_PMIC=y` so the AXP2202 OTP rails are untouched).
- Display stack: mainline `sun4i-drm` (`display-engine` -> `mixer0` -> `tcon-top` -> `tcon-lcd0` -> `sun6i-mipi-dsi` + `sun6i-mipi-dphy`) + `panel-generic-dsi` driving Brick Pro's `1024x768 @ 60 Hz` 4-lane MIPI DSI panel with runtime MIPI DCS ID probing (`0xda`/`0xdb`/`0xdc`) across all six Brick Pro panel revisions (`gh7003`, `otm1289a`, `er68576`, `st7703`, `nv3052`, `jd9168`, extracted from TG4040 v1.1.2 U-Boot) + `pwm-sun8i` / `pwm-backlight` (`PD23` PWM0, `PH11` enable).
- Video decode: built-in mainline `sunxi-cedrus` stateless V4L2 hardware video decoder (`allwinner,sun50i-a100-video-engine`, H.264 / 8-bit H.265 Main / VP8 / MPEG-2 into linear `NV12` DMA-BUF consumed by Runtime 1's GStreamer `v4l2codecs`; 10-bit HEVC is intentionally excluded so userspace falls back cleanly to software) behind `sun50i-iommu` (shared across VE master 2 and DE2 `mixer0` master 0, with `resume_noirq` register restore across suspend).
- Built-in controls: unified `trimui-i2c-joypad` driver (`TRIMUI Brick Pro Gamepad`) combining all 20 active-low GPIO buttons and both `i2c3` (`PE3`/`PE4`, 200 kHz) Hall-effect analog sticks (left `0x29`, right `0x28`, register `0xb0`, 16 ms polling) into one evdev gamepad device, plus `gpio-keys` volume rocker (`gpio-keys-vol` on `PD20`/`PD21`), `gpio-keys` FN switch (`PH19`), and `gpio-vibrator` rumble (`PH3`) — all pinouts and I2C calibration extracted from TG4040 v1.1.1 `trimui_inputd`.
- PMIC & power key: Brick Pro's AXP2202 on `r_i2c0` (`0x34`, `&r_intc` IRQ 0 wakeup source) bound via mainline `x-powers,axp717` (`CONFIG_REGULATOR_AXP20X=y`, `axp20x-pek` for `KEY_POWER` + s2idle wake filtering, shared `s2idle-freeze-tick-without-cpuidle.patch` so `CLOCK_MONOTONIC` freezes across `s2idle` without a cpuidle driver, `axp20x_adc`, `axp20x_battery`, and `axp20x_usb_power`), enabling `cldo4` (3.3 V LCD VDD) and `bldo1` (3.3 V Wi-Fi/BT) while keeping core OTP rails locked to their live measured voltages.
- Onboard audio: mainline `sun4i-codec` extended with `allwinner,sun50i-a100-codec` (`0x05096000`, `CLK_AUDIO_DAC` with `CLK_SET_RATE_PARENT` locking `pll-audio` to 24.576 / 22.5792 MHz, DMA DRQ 7), driving both the stereo speaker amplifier (`HPOUT` + `PH6` PA GPIO) and 3.5 mm headphone jack (`HPOUT` via `0x324`) with built-in `HMIC` jack detection (`GIC_SPI 25`, automatically muting `Speaker` when plugged), exposing `DAC Playback Volume` for Gizlet OS volume control.
- Wireless: Brick Pro's onboard Xradio XR829 SDIO Wi-Fi (`xradio_wlan.ko` + `xr829/{boot,fw,sdd}_xr829.bin`) and UART1 Bluetooth (`rfkill-gpio` on `PL2`, `BT_WAKE` on `PL4`, `8250_dw` A100 `CHCFG_AT_BUSY` UART patch, `hci_uart` H4, and udev-triggered `gizlet-xr829-bt.service` uploading `xr829/fw_xr829_bt.bin` and deriving a stable BD address from `wlan0`) are both wired out of the box; USB Wi-Fi and Bluetooth adapters (`rtl8xxxu`, `rtw88`, `mt7921u`, `aic8800dc`, `btusb`) remain supported as well.
- USB ports: Brick Pro declares `gizlet-usb-ports` with a switchable bottom OTG/charging USB-C port (`modes = "disabled", "host", "device"`, `default-mode = "disabled"`, `usb_otg` / `ehci0` / `ohci0`, `usb-role-switch` via shared `sun4i-usb-phy-role-switch.patch` and AXP717 `usb0_vbus_power-supply`, persisted via `gizlet-usb-mode`) and a dedicated fixed top Host USB-C port (`modes = "host"`, `ehci1` / `ohci1`, `PL8` 5 V VBUS) that stays available for peripherals regardless of bottom port mode.
- GPU stack (Plan A — 100% open-source mainline):
  - Kernel: Linux 7.1.2 `drivers/gpu/drm/imagination` (`powervr.ko`, `exp_hw_support=1`) with a small patch allowing optional `power-domains`.
  - Firmware: Imagination's published `powervr/rogue_22.102.54.38_v1.fw` (and sibling `22.67.54.30` / `22.68.54.30` firmwares under `LICENSE.powervr`).
  - Userspace (shared Runtime 1): Mesa 26.2 `powervr_mesa` Vulkan ICD + Zink (`PVR_I_WANT_A_BROKEN_VULKAN_DRIVER=1` passed to all systemd system services via `/usr/lib/systemd/system.conf.d/60-gizlet-powervr.conf` and auto-enabled in `gizlet-run` when `/sys/module/powervr` is present).
- Build & test:
  ```bash
  bazel build --config=a133 //targets/sd_image/soc/allwinner/a133:gizlet-os-a133
  bazel test --config=a133 //targets/sd_image/soc/allwinner/a133:image_test \
    //targets/sd_image/soc/allwinner/a133:rootfs_test \
    //targets/sd_image/soc/allwinner/a133:boot_test
  ```
