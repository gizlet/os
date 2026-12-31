# Anbernic RG351V

This profile targets the Anbernic RG351V (`3.5"` 640×480 vertical RK3326 handheld with single left analog stick, internal USB HID gamepad, onboard RTL8188FTV Wi-Fi, and dual microSD slots). [Board tree](gizlet-rg351v.dts) · [Panel 1 (NV3051D)](rg351v-panel1-nv3051d.dtsi) · [Panel 2 (ST7703)](rg351v-panel2-st7703.dtsi) · [Internal USB gamepad driver](oshpb-hid.c)

## Manual selection only

This profile has `detect = None` and is not selected automatically by U-Boot, because its `SARADC0` revision (`hwrev=rg351v`, `adc0=509`) overlaps with the EmuELEC clone boards and additional hardware revisions are needed before adding a mutually exclusive auto-detection branch.

Select **Anbernic RG351V** in the Gizlet desktop app when flashing or configuring a card, or write `rg351v.dtb` into `GIZLETBOOT/dtbs/selection.txt`.

First physical cold-boot `uboot.log` v2 fingerprint (`Gizlet OS v0.39.1`):

- `hwrev=rg351v`, `dtb_name=rk3326-anbernic-rg351v.dtb`, `soc=px30`, `ram_mb=1024`, `pmic_id=8174(rk817@0x20)`, `emmc=no(rc=init:-95)`
- `i2c0_addrs=0x20`, `i2c1_addrs=0x3c`, `i2c2_addrs=none`
- `adc0=509`, `adc1=487`, `adc2=496`, `gizlet_lcd_rst=unknown` (`lcd_rst=HF`)
- `gpio_key=rst=HFFF pwr=FFFF amux=FFHH audio=FH misc=FLFF`
- `gpio0_safe=A2:F B5:F B7:L C1:F C2:H C3:H`
- `gpio2_map=FFFFFFFF FFFFFL-H HFLFFLHL`
- `gpio3_map=FFFFFFFF FFHFLFFH FFFFFFFF FFFFFLLL`

## Display panels

Both RG351V display revisions share four-lane MIPI DSI, `vcc_lcd` power, `GPIO3_PC0` reset, and `pwm1` backlight. Before DRM registers modes, the kernel probes MIPI DCS `0x04` (falling back to `0xDA` / `0xDB` / `0xDC`):

- **Panel 1 (NV3051D, default)**: 640×480 @ 25.5 MHz (`850×500`, exact 60.00 Hz, `flags=0xe03`), matching the stock RG351V Panel 1 186-command DCS sequence byte for byte (verified on hardware with `display ID 30 52 01 (04=3 da..dc=0)`).
- **Panel 2 (ST7703)**: 640×480 @ 50 MHz (`60.30 Hz`, `flags=0xa03`), selected automatically when the reported display ID matches `[38 21 1f]` or `[83 12 f1]`.

## Hardware notes

- **Internal USB hub & gamepad**: RG351V wires an internal 4-port USB 2.0 hub (`05e3:0608` GL850G, hosting the `1209:3100` OpenSimHardware OSH PB Controller gamepad, the `LDO_REG9`-powered RTL8188FTV Wi-Fi adapter, and the external OTG port) behind `&usb20_otg` (`ff300000.usb`). Therefore `&u2phy_otg` is enabled and `&usb20_otg` runs in fixed `host` mode (`gizlet-usb-ports` advertises `modes = "host"`) with `vbus-supply = <&otg_switch>`, powered by RK817's `OTG_SWITCH` (`vcc9-supply = <&usb_midu>`, `regulator-boot-on`, `regulator-off-in-suspend`). [oshpb-hid.c](oshpb-hid.c) is a board-scoped HID driver that registers only on `anbernic,rg351v` and translates Report ID 1 into standard Linux gamepad events (`BTN_EAST/SOUTH/NORTH/WEST`, `BTN_TL/TR/TL2/TR2`, `BTN_SELECT`, `BTN_START`, `BTN_MODE` for the front F key, `BTN_THUMBL`, `BTN_DPAD_*`, `ABS_X/Y`) plus optional `pwm0` rumble.
- **Volume & audio**: Uses `gpio-keys-vol` (`GPIO2_PA0` / `GPIO2_PA1` with `autorepeat`) and direct RK817 `rk817_int` audio (`SPKO` speaker, `HPOL`/`HPOR` headphones, no external speaker amplifier). `GPIO2_PC6` headphone jack detection is `GPIO_ACTIVE_LOW` (externally pulled high when unplugged, `audio=FH` at cold boot, grounded when a 3.5 mm plug is inserted).
- **Storage, power, and clocks**: Both TF1 (`&sdmmc`) and TF2 (`&sdio`, mounted at `/media/tf2` by [90-r36-rg351v-disks.rules](90-r36-rg351v-disks.rules)) are locked to 3.3 V 50 MHz High-Speed (`no-1-8-v`, `vcc_sd` `regulator-always-on`). Battery capacity is 3500 mAh with `r36-battery-common.dtsi` and `dc_det` on `GPIO0_PB3`. CPU/GPU OPPs inherit `r36-opp-common.dtsi` (defaulting to fixed 1008 MHz CPU / 480 MHz GPU via `gizlet_freq`).

## Hardware acceptance

- **Verified on hardware (`v0.39.1` / `v0.41.0`)**: Cold-boot `uboot.log` v2 fingerprint, Panel 1 NV3051D bring-up (`30 52 01`, DRM `640×480@60`, Panfrost Mali-G31 MC1), dual TF1/TF2 50 MHz storage, RK817 PMIC / battery gauge / `gpio-keys-vol`, `GPIO_ACTIVE_LOW` headphone jack detection (`Playback Mux=SPK` unplugged), `&u2phy_otg` init without disabled-PHY warnings, internal USB hub `05e3:0608` enumeration, and zero failed systemd units.
- **Pending hardware retest**: Downstream USB hub enumeration after preserving `vbus-supply` (`otg_switch`) across DWC2 host bus suspend (`1209:3100` gamepad mapping/rumble, onboard RTL8188FTV Wi-Fi, external OTG port), live headphone plug/unplug switching, suspend/resume recovery, and Panel 2 (ST7703).
