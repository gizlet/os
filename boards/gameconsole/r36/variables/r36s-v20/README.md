# Game Console R36S V20 (Clone Type 1)

This profile targets R36S EmuELEC clone boards in the Clone Type 1 family (matching the stock `rf3536k3ka.dtb` card and `R36S-V20 2025-05-18` series, ArkOS4Clone *Clone Type 1 Panel 1 Without Amplifier*). Compared to [G80C / G80CA (Clone Type 2)](../g80c/README.md), Clone Type 1 uses `GPIO0_B5` for LCD power, `GPIO3_B7` for LCD reset, `GPIO2_B4` for joypad `amux-en`, a 2808 mAh battery profile, 3.3 V 50 MHz TF1 (`no-1-8-v`, `non-removable`), and disables `uart5` and unpopulated internal eMMC (`ff390000`). [Board tree](gizlet-r36s-v20.dts) · [Panel 8 (ST7703)](r36s-v20-panel8-st7703.dtsi) · [Panel 9 (NV3051D)](r36s-v20-panel9-nv3051d.dtsi)

## Signal detection

U-Boot records `gizlet_soc` (`px30` / `px30s`), `gizlet_adc0`, `gizlet_adc2`, `gizlet_emmc` (`yes` / `no`, skipped on `r33s`), and `SARADC1` `amux-en` probe readings (`gizlet_amux_off`, `gizlet_amux_b4`, `gizlet_amux_off2`, `gizlet_amux_b3`) into `uboot.log`:

- The tested physical R36S-V20 reported `hwrev=rg351v`, `gizlet_adc0=508`, `gizlet_adc2=1020`, `gizlet_emmc=no` (`init:-95`), sharing `hwrev=rg351v` + `gizlet_emmc=no` with G80C / G80CA.
- Place an empty `force-r36s-v20` file on `GIZLETBOOT` until the `amux-en` (`GPIO2_B4` vs `GPIO2_B3`) probe measurements are confirmed on physical Type 1 (V20) and Type 2 (MAX2) units and wired into automatic selection.

## Display panels

Both Clone Type 1 display variants share four-lane MIPI DSI, power on GPIO0_B5 (`vcc18_lcd0`), reset on GPIO3_B7, and `pwm1` backlight. Before DRM registers modes, the kernel probes MIPI DCS `0x04` (falling back to `0xDA` / `0xDB` / `0xDC`) and logs the 3-byte ID in `gizlet.log`:

- **Panel 8 (ST7703, default)**: 640×480 @ 30 MHz (58.50 Hz stock timing default, 60.02 Hz alternate), matching the inspected stock `rf3536k3ka.dtb` initialization sequence byte for byte. Tested physical R36S-V20 hardware reported `display ID 40 00 03 (04=3 da..dc=0)` and rendered cleanly.
- **Panel 9 (NV3051D)**: 640×480 @ 23.04 MHz (60.00 Hz default; 59.97 Hz and 80.05 Hz alternates), selected automatically when the reported display ID matches `[30 52 01]`.

## Hardware notes

The stock `rf3536k3ka.dtb` (`f99a0884...`) omits `use-ext-amplifier`, so this tree enables `rk817-sound-simple` (`R36S-V20`, headphone jack detect on GPIO2_C6) using the default `gizlet-audio-jack` `Playback Mux` routing. Controls keep the `eeclone` 17-GPIO layout (`amux-en` GPIO2_B4, channel mapping `<2 3 1 0>`, `invert-absx` / `invert-absy`) and `SARADC2` volume ladder. `usb20_otg` runs in host mode with VBUS on GPIO3_A4 (`vcc_host`).

Real R36S-V20 hardware stalls in `dw_mmc` during 1.8 V UHS-I switching and stalls on `ff178000.serial` when `uart5` is enabled as `/dev/console`; matching the stock `rf3536k3ka.dtb` and community `southoz-v20` trees, this DTB locks TF1 (`&sdmmc`) to 3.3 V 50 MHz (`no-1-8-v`, `non-removable`, `disable-wp`) and disables `&uart5` and unpopulated `&emmc`.

`root=PARTUUID=36335030-02` finds TF1 partition 2 reliably. [90-r36-v20-disks.rules](90-r36-v20-disks.rules) mounts TF2 (`ff380000.mmc`) at `/media/tf2` and any internal eMMC partitions (`ff390000.mmc`) read-only at `/media/emmc/p<number>`.

## Hardware acceptance

Verified on physical R36S-V20 hardware (booted to Launcher with zero failed systemd units when `cpufreq-dt` was isolated out):
- Panel 8 ST7703 display (`display ID 40 00 03`), backlight, D-pad, both analog sticks, face/shoulder/FN buttons, volume +/- keys, speaker audio (`R36S-V20`), battery gauge (2808 mAh), and TF2 slot (`ff380000.mmc`) all verified working.
- Remaining physical checks: confirm `gizlet_soc` (`px30` vs `px30s`) and the capped `cpu0_opp_table` (816 MHz @ 1.10 V / 1008 MHz @ 1.15 V) with `cpufreq-dt` enabled, and confirm `gizlet_amux_*` readings to replace manual `force-r36s-v20`.
