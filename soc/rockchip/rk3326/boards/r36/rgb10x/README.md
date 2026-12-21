# Powkiddy RGB10X

This profile targets the Powkiddy RGB10X (`3.5"` 640×480 horizontal RK3326 handheld with a single left analog stick, dual microSD slots, GPIO/SARADC controls, and no onboard Wi-Fi). [Board tree](gizlet-rgb10x.dts) · [NV3051D panel](rgb10x-panel-nv3051d.dtsi) · [ST7703 panel](rgb10x-panel-st7703.dtsi)

## Manual selection only

This profile has `detect = None` and is not selected automatically by U-Boot, because RGB10X reports `hwrev=r33s` (`adc0 ≈ 165`), colliding directly with the original R36S (`r36s-v30`).

Select **Powkiddy RGB10X** in the Gizlet desktop app when flashing or configuring a card, or write `rgb10x.dtb` into `GIZLETBOOT/dtbs/selection.txt`.

## Display panels

Before DRM registers modes, `dtbs/rgb10x.dtb` reads the MIPI DSI display ID (`0x04`, falling back to `0xDA` / `0xDB` / `0xDC`) and logs it in `gizlet.log`:

- **NV3051D (default)**: 640×480 @ 24.15 MHz (`762×504`, `flags=0xa03`), driven by `rocknix,generic-dsi` with `gizlet,full-panel-init`, `vcc_lcd` power, `GPIO3_PC0` reset, and `pwm1` backlight. The 185-command DCS initialization sequence matches mainline Linux's `powkiddy,rk2023-panel` (`panel-newvision-nv3051d.c`) byte for byte (verified by [verify.py](verify.py)).
- **ST7703 (alternate)**: 640×480 @ 50 MHz (`60.30 Hz`, `flags=0xa03`), automatically selected when the display ID matches `[38 21 1f]` or `[83 12 f1]`.

## Hardware notes

- **Controls**: Uses `rocknix-singleadc-joypad` inherited from `rk3326-powkiddy-rgb10x.dts` (single left analog stick with `invert-absx` / `invert-absy`; front `-` key mapped to `BTN_MODE` for the Gizlet FN menu and `+` mapped to `BTN_THUMBR`). Its evdev identity is aligned to `r36s_Gamepad` (`0x0001:0x1188`) so SDL2 mappings and A/B swap settings exported by `gizlet-launcher` match automatically. Volume keys use `gpio-keys-vol` (`GPIO2_PA0` / `GPIO2_PA1` with `autorepeat`).
- **Audio**: Uses direct RK817 `rk817_int` routing (`SPKO` speaker, `HPOL`/`HPOR` headphones with `GPIO2_PC6` jack detect, no external speaker amplifier).
- **USB OTG**: `&usb20_otg` runs in `otg` mode with `usb-role-switch` (`role-switch-default-mode = "peripheral"`), `vbus-supply = <&vcc_host>` (`GPIO0_PB7`, with `regulator-boot-on` and `regulator-always-on` removed for safe 0 V boot), and `gizlet-usb-ports` exposing `disabled`, `host`, and `device`.
- **Storage, power, and clocks**: Both TF1 (`&sdmmc`) and TF2 (`&sdio`, mounted at `/media/tf2` by [90-r36-rgb10x-disks.rules](90-r36-rgb10x-disks.rules)) are locked to 3.3 V 50 MHz High-Speed (`no-1-8-v`, `vcc_sd` `regulator-always-on`). Battery capacity is 2800 mAh with `r36-battery-common.dtsi` and `dc_det` on `GPIO0_PB3`. CPU/GPU OPPs inherit `r36-opp-common.dtsi` (defaulting to fixed 1008 MHz CPU / 480 MHz GPU via `gizlet_freq`).

## Hardware acceptance

This profile is a community-derived adaptation rebuilt cleanly on `rk3326-powkiddy-rgb10x.dts` and verified by Bazel device-tree, DCS digest, rootfs, and boot-selection tests. Physical RGB10X verification — confirming display bring-up and panel ID, left analog stick directions, `+/-` button behavior, audio jack switching, OTG host/device mode, and cold-boot `uboot.log` fingerprints — remains to be completed on hardware.
