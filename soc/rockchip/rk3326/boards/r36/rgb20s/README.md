# Powkiddy RGB20S

This profile targets the Powkiddy RGB20S (`3.5"` 640×480 vertical RK3326 handheld with dual analog sticks, dual microSD slots, GPIO/SARADC controls, PWM rumble, and no onboard Wi-Fi). [Board tree](gizlet-rgb20s.dts) · [NV3051D panel](rgb20s-panel-nv3051d.dtsi) · [ST7703 panel](rgb20s-panel-st7703.dtsi)

## Manual selection only

This profile has `detect = None` and is not selected automatically by U-Boot, because no physical RGB20S cold-boot `uboot.log` fingerprint has been captured yet and RGB20S hardware revisions can collide with existing RK3326 `hwrev` ranges.

Select **Powkiddy RGB20S** in the Gizlet desktop app when flashing or configuring a card, or write `rgb20s.dtb` into `GIZLETBOOT/dtbs/selection.txt`.

## Display panels

Before DRM registers modes, `dtbs/rgb20s.dtb` reads the MIPI DSI display ID (`0x04`, falling back to `0xDA` / `0xDB` / `0xDC`) and logs it in `gizlet.log`:

- **NV3051D (default)**: 640×480 @ 26.4 MHz (`880×500`, exact 60.00 Hz, `flags=0xe03`), driven by `rocknix,generic-dsi` with `gizlet,full-panel-init`, `vcc_lcd` power, `GPIO3_PC0` reset, and `pwm1` backlight. The 186-command DCS initialization sequence matches the upstream ROCKNIX RGB20S DTB byte for byte (verified by [verify.py](verify.py)).
- **ST7703 (alternate)**: 640×480 @ 50 MHz (`60.30 Hz`, `flags=0xa03`), automatically selected when the display ID matches `[38 21 1f]` or `[83 12 f1]`.

## Hardware notes

- **Controls**: Uses `rocknix-singleadc-joypad` (`r36s_Gamepad`) inherited from `rk3326-powkiddy-rgb20s.dts` with 16 GPIO buttons, dedicated `FN` (`BTN_MODE` on `GPIO2_PA4`), dual analog sticks (`invert-absx`, `invert-absy`), and `pwm0` rumble (`GPIO0_PB7`). Volume keys use `gpio-keys-vol` (`GPIO2_PA0` / `GPIO2_PA1` with `autorepeat`).
- **Audio**: Uses direct RK817 `rk817_int` routing (`SPKO` speaker, `HPOL`/`HPOR` headphones with `GPIO2_PC6` jack detect, no external speaker amplifier).
- **USB OTG**: Because `GPIO0_PB7` drives the `pwm0` rumble motor (`vcc_host` deleted), `&usb20_otg` runs in `otg` mode with `usb-role-switch` (`role-switch-default-mode = "peripheral"`), `vbus-supply = <&otg_switch>` (RK817 internal `OTG_SWITCH` without `regulator-boot-on` for safe 0 V boot), and `gizlet-usb-ports` exposing `disabled`, `host`, and `device`.
- **Storage, power, and clocks**: Both TF1 (`&sdmmc`) and TF2 (`&sdio`, mounted at `/media/tf2` by [90-r36-rgb20s-disks.rules](90-r36-rgb20s-disks.rules)) are locked to 3.3 V 50 MHz High-Speed (`no-1-8-v`, `vcc_sd` `regulator-always-on`). Battery capacity is 3500 mAh with `r36-battery-common.dtsi`, `rockchip,resistor-sense-micro-ohms = <0>`, and `dc_det` on `GPIO0_PB3`. CPU/GPU OPPs inherit `r36-opp-common.dtsi` (defaulting to fixed 1008 MHz CPU / 480 MHz GPU via `gizlet_freq`).

## Hardware acceptance

This profile is a community-derived adaptation rebuilt cleanly on `rk3326-powkiddy-rgb20s.dts` and verified by Bazel device-tree, DCS digest, rootfs, and boot-selection tests. Physical RGB20S verification — confirming display bring-up and panel ID, dual analog stick directions, `pwm0` rumble, audio jack switching, OTG host/device mode, and cold-boot `uboot.log` `adc0` fingerprints — remains to be completed on hardware.
