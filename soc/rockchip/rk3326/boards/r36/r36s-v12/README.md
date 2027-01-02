# Game Console R36S V12 (Clone Type 2 With Amplifier)

This profile targets R36S clone mainboards in the `R36S-V12` Clone Type 2 With Amplifier family (BGA221 eMCP 1 GB LPDDR3 + 8 GB internal eMMC, external speaker amplifier on `GPIO3_PA7`, factory DTB `rk3326-r36s-type2-panel1-with-amp-linux.dtb`). [Board tree](gizlet-r36s-v12.dts) · [Panel 8 (ST7703)](r36s-v12-panel8-st7703.dtsi) · [Panel 9 (NV3051D)](r36s-v12-panel9-nv3051d.dtsi)

## Signal detection

Like R36MAX2 and G80C / G80CA, `R36S-V12` uses the `rg351v` SARADC0 divider and wires LCD reset to `GPIO3_PD3` (Clone Type 2, `lcd_rst=FL`), while carrying an 8 GB internal eMMC (`emmc_mb=7456`, `gizlet_emmc_size=8g`) rather than R36MAX2's 4 GB eMMC (`gizlet_emmc_size=4g`) or G80C's absent eMMC (`gizlet_emmc=no`):

- `hwrev=rg351v` + `gizlet_emmc=yes` + `gizlet_emmc_size=4g` + `gizlet_lcd_rst=d3` selects `r36max-1024.dtb` (R36MAX2).
- `hwrev=rg351v` + `gizlet_emmc=yes` + `gizlet_emmc_size=8g` + `gizlet_lcd_rst=d3` selects `r36s-v12.dtb` (R36S-V12).
- `hwrev=rg351v` + `gizlet_emmc=no` + `gizlet_lcd_rst=d3` selects `g80c.dtb` (G80C / G80CA).
- `hwrev=rg351v` + `gizlet_emmc=no` + `gizlet_lcd_rst=b7` selects `r36s-v20.dtb` (R36S-V20).

Write `r36s-v12.dtb` into `GIZLETBOOT/dtbs/selection.txt` to select `dtbs/r36s-v12.dtb` directly if a board falls outside those signals.

## Display panels

Both Clone Type 2 display variants share four-lane MIPI DSI, power on `GPIO3_PA3`, reset on `GPIO3_PD3`, and `pwm1` backlight. Before DRM registers modes, the kernel probes MIPI DCS `0x04` (falling back to `0xDA` / `0xDB` / `0xDC`):

- **Panel 8 (ST7703, default)**: 640×480 @ 30 MHz (58.50 Hz stock timing default, 60.02 Hz alternate), matching the factory eMMC DTB extracted from physical `R36S-V12` hardware.
- **Panel 9 (NV3051D)**: 640×480 @ 30 MHz (`flags=0xe03`, 59.97 Hz default, 80.05 Hz alternate), selected automatically when the reported display ID matches `[30 52 01]`, `[30 52 02]`, or `[fe 52 02]`.

## Hardware notes

The board uses the RK817 PMIC (`id=8175`) with an external speaker amplifier on `GPIO3_PA7` (`rk817-sound-amplified`, card `R36SV12`) and headphone jack detect on `GPIO2_PC6`. Shared [`rockchip-route-audio`](../../../../common/config/route-audio) detects the `'Internal Speakers'` ALSA pin switch, locks `Playback Mux` to `HP`, and toggles `'Internal Speakers'` via `gizlet-audio-jack`. There is no onboard Wi-Fi chip; `usb20_otg` (`port-otg`) defaults to `disabled` (0 V, `USB_ROLE_NONE`) so booting with a computer cable attached never back-feeds 5 V. Switch explicitly to `host` (hold `A` for 2 s in **Settings → USB** to enable 5 V VBUS via `GPIO3_PA4` `vcc_host` for external USB adapters) or `device` (CDC-NCM computer mode).

Controls follow the `eeclone` 17-GPIO button layout (`FN` on `GPIO3_PB2`, `R2` on `GPIO3_PB4`, `L2` on `GPIO3_PB6`), `SARADC2` volume ladder (`gpio-keys-vol`), and `SARADC1` dual analog sticks with `amux-en` on `GPIO2_PB3`, channel mapping `<2 3 1 0>`, and `invert-absx` / `invert-absy`. [90-r36-v12-disks.rules](90-r36-v12-disks.rules) mounts TF2 (`ff380000.mmc`) at `/media/tf2` and internal 8 GB eMMC partitions (`ff390000.mmc`, High-Speed without HS200) read-only at `/media/emmc/p<number>`.

## Hardware acceptance

This profile is derived directly from U-Boot v2 cold-boot telemetry (`hwrev=rg351v`, `adc0=513`, `adc2=1020`, `pmic_id=8175`, `emmc=yes`, `emmc_mb=7456`, `cid=15:Q72SMB:00`, `lcd_rst=FL`, `audio=LL`) and the factory eMMC DTB (`rk3326-r36s-type2-panel1-with-amp-linux.dtb`) extracted from a physical `R36S-V12` unit, verified by Bazel device-tree, DCS digest, rootfs, and boot-selection tests. Full Linux cold-boot and peripheral acceptance on physical `R36S-V12` hardware remain to be completed after flashing this image.
