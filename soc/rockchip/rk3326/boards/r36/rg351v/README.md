# Anbernic RG351V

This profile targets the Anbernic RG351V (`3.5"` 640×480 vertical RK3326 handheld with single left analog stick, internal USB HID gamepad, onboard RTL8188FTV Wi-Fi, and dual microSD slots). [Board tree](gizlet-rg351v.dts) · [Panel 1 (NV3051D)](rg351v-panel1-nv3051d.dtsi) · [Panel 2 (ST7703)](rg351v-panel2-st7703.dtsi) · [Internal USB gamepad driver](oshpb-hid.c)

## Manual selection only

This profile has `detect = None` and is not selected automatically by U-Boot, because its `SARADC0` revision (`hwrev=rg351v`) overlaps with the EmuELEC clone boards and no physical RG351V cold-boot `uboot.log` fingerprint has been captured yet.

Select **Anbernic RG351V** in the Gizlet desktop app when flashing or configuring a card, or write `rg351v.dtb` into `GIZLETBOOT/dtbs/selection.txt`.

## Display panels

Both RG351V display revisions share four-lane MIPI DSI, `vcc_lcd` power, `GPIO3_PC0` reset, and `pwm1` backlight. Before DRM registers modes, the kernel probes MIPI DCS `0x04` (falling back to `0xDA` / `0xDB` / `0xDC`):

- **Panel 1 (NV3051D, default)**: 640×480 @ 25.5 MHz (`850×500`, exact 60.00 Hz, `flags=0xe03`), matching the stock RG351V Panel 1 186-command DCS sequence byte for byte.
- **Panel 2 (ST7703)**: 640×480 @ 50 MHz (`60.30 Hz`, `flags=0xa03`), selected automatically when the reported display ID matches `[38 21 1f]` or `[83 12 f1]`.

## Hardware notes

- **Internal USB hub & gamepad**: RG351V wires an internal USB hub (hosting the `1209:3100` OpenSimHardware OSH PB Controller gamepad, the `LDO_REG9`-powered RTL8188FTV Wi-Fi adapter, and the external OTG port) behind `&usb20_otg` (`ff300000.usb`). Therefore `&usb20_otg` runs in fixed `host` mode (`gizlet-usb-ports` advertises `modes = "host"`). [oshpb-hid.c](oshpb-hid.c) is a board-scoped HID driver that registers only on `anbernic,rg351v` and translates Report ID 1 into standard Linux gamepad events (`BTN_EAST/SOUTH/NORTH/WEST`, `BTN_TL/TR/TL2/TR2`, `BTN_SELECT`, `BTN_START`, `BTN_MODE` for the front F key, `BTN_THUMBL`, `BTN_DPAD_*`, `ABS_X/Y`) plus optional `pwm0` rumble.
- **Volume & audio**: Uses `gpio-keys-vol` (`GPIO2_PA0` / `GPIO2_PA1` with `autorepeat`) and direct RK817 `rk817_int` audio (`SPKO` speaker, `HPOL`/`HPOR` headphones with `GPIO2_PC6` jack detect, no external speaker amplifier).
- **Storage, power, and clocks**: Both TF1 (`&sdmmc`) and TF2 (`&sdio`, mounted at `/media/tf2` by [90-r36-rg351v-disks.rules](90-r36-rg351v-disks.rules)) are locked to 3.3 V 50 MHz High-Speed (`no-1-8-v`, `vcc_sd` `regulator-always-on`). Battery capacity is 3500 mAh with `r36-battery-common.dtsi` and `dc_det` on `GPIO0_PB3`. CPU/GPU OPPs inherit `r36-opp-common.dtsi` (defaulting to fixed 1008 MHz CPU / 480 MHz GPU via `gizlet_freq`).

## Hardware acceptance

This profile is a community-derived adaptation verified by Bazel kernel compilation, device-tree, DCS digest, rootfs, and boot-selection tests. Physical RG351V acceptance — confirming both Panel 1 and Panel 2 bring-up, `1209:3100` button/stick/F-key mapping and PWM rumble, onboard RTL8188FTV Wi-Fi, audio jack routing, and cold-boot `uboot.log` fingerprints — remains to be completed on hardware.
