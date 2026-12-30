# Game Console R36S V20 (Clone Type 1)

This profile targets R36S EmuELEC clone boards in the Clone Type 1 family (matching the stock `rf3536k3ka.dtb` card and `R36S-V20 2025-05-18` series, ArkOS4Clone *Clone Type 1 Panel 1 Without Amplifier*). Compared to [G80C / G80CA (Clone Type 2)](../r36-g80ca/README.md), Clone Type 1 uses `GPIO0_B5` for LCD power, `GPIO3_B7` for LCD reset, `GPIO2_B4` for joypad `amux-en`, a 2808 mAh battery profile, 3.3 V 50 MHz TF1 (`no-1-8-v`, `non-removable`), shared RK3326 OPP / clock-mode policy (`r36-opp-common.dtsi`, fixed `1008 MHz` CPU / `480 MHz` GPU by default), and disables unpopulated internal eMMC (`ff390000`). [Board tree](gizlet-r36s-v20.dts) · [Panel 8 (ST7703)](r36s-v20-panel8-st7703.dtsi) · [Panel 9 (NV3051D)](r36s-v20-panel9-nv3051d.dtsi)

## Signal detection

U-Boot records `gizlet_emmc` (`yes` / `no`, skipped on `r33s`), `gizlet_lcd_rst` (`b7` / `d3` / `unknown` / `skipped`), and compact diagnostics (`gizlet_diag`, including `adc0`, `adc2`, `emmc_rc`, `emmc_mb`, and `lcd_rst`) into `uboot.log`:

- The tested physical R36S-V20 reported `hwrev=rg351v`, `adc0=508`, `adc2=1020`, `gizlet_emmc=no` (`init:-95`), and `lcd_rst=LF` (`gizlet_lcd_rst=b7`: `GPIO3_PB7` clamped low by the unpowered panel, `GPIO3_PD3` floating — the exact complement of Clone Type 2's `FL` / `d3`).
- `hwrev=rg351v` + `gizlet_emmc=no` + `gizlet_lcd_rst=b7` selects `dtbs/r36s-v20.dtb` automatically with no manual override. Write `r36s-v20.dtb` into `GIZLETBOOT/dtbs/selection.txt` only if a board falls outside those signals.

## Display panels

Both Clone Type 1 display variants share four-lane MIPI DSI, power on GPIO0_B5 (`vcc18_lcd0`), reset on GPIO3_B7, and `pwm1` backlight. Before DRM registers modes, the kernel probes MIPI DCS `0x04` (falling back to `0xDA` / `0xDB` / `0xDC`) and logs the 3-byte ID in `gizlet.log`:

- **Panel 8 (ST7703, default)**: 640×480 @ 30 MHz (58.50 Hz stock timing default, 60.02 Hz alternate), matching the inspected stock `rf3536k3ka.dtb` initialization sequence byte for byte. Tested physical R36S-V20 hardware reported `display ID 40 00 03 (04=3 da..dc=0)` and rendered cleanly.
- **Panel 9 (NV3051D)**: 640×480 @ 30 MHz (`flags=0xe03` with `MIPI_DSI_CLOCK_NON_CONTINUOUS`; 59.97 Hz default, 80.05 Hz alternate), selected automatically when the reported display ID matches `[30 52 01]`, `[30 52 02]`, or `[fe 52 02]`.

## Hardware notes

The stock `rf3536k3ka.dtb` (`f99a0884...`) omits `use-ext-amplifier`, so this tree enables `rk817-sound-simple` (`R36S-V20`, headphone jack detect on GPIO2_C6) using the default `gizlet-audio-jack` `Playback Mux` routing. Controls keep the `eeclone` 17-GPIO layout (`amux-en` GPIO2_B4, channel mapping `<2 3 1 0>`, `invert-absx` / `invert-absy`) and `SARADC2` volume ladder. `usb20_otg` (`port-otg`) defaults to `disabled` (0 V, `USB_ROLE_NONE`) so booting with a computer cable attached never back-feeds 5 V; switch explicitly to `host` (hold `A` for 2 s in **Settings → USB** to enable 5 V VBUS via GPIO3_A4 `vcc_host` for external USB Wi-Fi/peripherals) or `device` (CDC-NCM computer mode).

Real R36S-V20 hardware stalls in `dw_mmc` during 1.8 V UHS-I switching on some SD cards and crashes under `cpufreq-dt` when scaling down to `600 MHz @ 0.95 V`; this DTB locks TF1 (`&sdmmc`, `non-removable`, `disable-wp`) and TF2 (`&sdio`) to 3.3 V 50 MHz (`no-1-8-v`), includes the shared RK3326 `r36-opp-common.dtsi` (defaulting to fixed `1008 MHz @ 1.175 V` CPU / `480 MHz @ 1.125 V` GPU with customizable `[min, max]` ranges in **Settings → Performance**), disables unpopulated `&emmc`, and keeps `&uart5` (`uart5_xfer`) enabled so `/dev/console` (`ttyS2`) backs `gizlet-session.service` alongside `gizlet-splash`.

`root=PARTUUID=36335030-02` finds TF1 partition 2 reliably. [90-r36-v20-disks.rules](90-r36-v20-disks.rules) mounts TF2 (`ff380000.mmc`) at `/media/tf2` and any internal eMMC partitions (`ff390000.mmc`) read-only at `/media/emmc/p<number>`.

## Hardware acceptance

Verified on physical R36S-V20 hardware (booted to Launcher with `cpufreq-dt` active at 816–1008 MHz / 1.15 V and zero failed systemd units):
- Panel 8 ST7703 display (`display ID 40 00 03`), backlight, D-pad, both analog sticks, face/shoulder/FN buttons, volume +/- keys, speaker audio (`R36S-V20`), battery gauge (2808 mAh), and TF2 slot (`ff380000.mmc`) all verified working.
- Verified U-Boot signals: `hwrev=rg351v`, `gizlet_emmc=no`, `lcd_rst=LF` (`gizlet_lcd_rst=b7`).
