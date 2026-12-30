# Anbernic RG351MP

This profile targets the Anbernic RG351MP (`3.5"` 640×480 horizontal RK3326 handheld with dual analog sticks, dual microSD slots, GPIO/SARADC controls, and no onboard Wi-Fi). [Board tree](gizlet-rg351mp.dts) · [NV3051D panel](rg351mp-panel-nv3051d.dtsi)

## Manual selection only

This profile has `detect = None` and is not selected automatically by U-Boot, because no physical RG351MP cold-boot `uboot.log` fingerprint has been captured yet.

Select **Anbernic RG351MP** in the Gizlet desktop app when flashing or configuring a card, or write `rg351mp.dtb` into `GIZLETBOOT/dtbs/selection.txt`.

## Display panel

- **NV3051D**: 640×480 @ 26.4 MHz (`880×500`, exact 60.00 Hz, `flags=0xe03`), driven by `rocknix,generic-dsi` with `gizlet,full-panel-init`, `vcc_lcd` power, `GPIO3_PC0` reset, and `pwm1` backlight. The 186-command DCS initialization sequence matches the stock RG351MP DTB byte for byte (verified by [verify.py](verify.py)).

## Hardware notes

- **Controls**: Uses the shared GPIO + SARADC `rocknix-singleadc-joypad` wiring inherited from `rk3326-gameconsole-r36s.dts` with the absent `sw13` (FN) node removed; holding `SELECT` opens the Gizlet system menu. Volume keys use `gpio-keys-vol` (`GPIO2_PA0` / `GPIO2_PA1` with `autorepeat`).
- **Audio**: Uses direct RK817 `rk817_int` routing (`SPKO` speaker, `HPOL`/`HPOR` headphones with `GPIO2_PC6` jack detect, no external speaker amplifier).
- **USB OTG**: `&usb20_otg` runs in `otg` mode with `usb-role-switch` (`role-switch-default-mode = "peripheral"`), `vbus-supply = <&otg_switch>` (with `regulator-boot-on` removed for safe 0 V boot), and `gizlet-usb-ports` exposing `disabled`, `host`, and `device`.
- **Storage, power, and clocks**: Both TF1 (`&sdmmc`) and TF2 (`&sdio`, mounted at `/media/tf2` by [90-r36-rg351mp-disks.rules](90-r36-rg351mp-disks.rules)) are locked to 3.3 V 50 MHz High-Speed (`no-1-8-v`, `vcc_sd` `regulator-always-on`). Battery capacity is set to 3500 mAh with `r36-battery-common.dtsi` and `dc_det` on `GPIO0_PB3`. CPU/GPU OPPs inherit `r36-opp-common.dtsi` (defaulting to fixed 1008 MHz CPU / 480 MHz GPU via `gizlet_freq`).

## Hardware acceptance

This profile is a community-derived adaptation verified by Bazel device-tree, DCS digest, rootfs, and boot-selection tests. Physical RG351MP verification — confirming display timings, dual analog stick directions, audio jack switching, OTG host/device mode, and cold-boot `uboot.log` `adc0` fingerprints — remains to be completed on hardware.
