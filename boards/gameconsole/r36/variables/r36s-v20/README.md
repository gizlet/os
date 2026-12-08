# Game Console R36S V20 (Clone Type 1)

This profile targets R36S EmuELEC clone boards in the Clone Type 1 family (matching the stock `rf3536k3ka.dtb` card and `R36S-V20 2025-05-18` series, ArkOS4Clone *Clone Type 1 Panel 1 Without Amplifier*). Compared to [G80C / G80CA (Clone Type 2)](../g80c/README.md), Clone Type 1 uses `GPIO0_B5` for LCD power, `GPIO3_B7` for LCD reset, `GPIO2_B4` for joypad `amux-en`, a 2808 mAh battery profile, and keeps internal eMMC (`ff390000`) enabled. [Board tree](gizlet-r36s-v20.dts) · [Panel 8 (ST7703)](r36s-v20-panel8-st7703.dtsi) · [Panel 9 (NV3051D)](r36s-v20-panel9-nv3051d.dtsi)

## Signal detection

U-Boot records raw `SARADC0` (`gizlet_adc0`), `SARADC2` (`gizlet_adc2`), and `gizlet_emmc` (`yes`/`no`, skipped only on `r33s`) into `uboot.log`:

- `hwrev=v00` + `gizlet_emmc=yes` selects `r36s-v20.dtb` automatically.
- Because stock EmuELEC cards hardcode `/rf3536k3ka.dtb` without recording a live `SARADC0` value, place an empty `force-r36s-v20` file on `GIZLETBOOT` if a unit's `SARADC0` divider falls into another `hwrev` band or if the unit uses LPDDR3 without eMMC. Reading `uboot.log` after a cold boot reports the exact `gizlet_adc0` and `gizlet_emmc` values.

## Display panels

Both Clone Type 1 display variants share four-lane MIPI DSI, power on GPIO0_B5 (`vcc18_lcd0`), reset on GPIO3_B7, and `pwm1` backlight. Before DRM registers modes, the kernel probes MIPI DCS `0x04` (falling back to `0xDA` / `0xDB` / `0xDC`) and logs the 3-byte ID in `gizlet.log`:

- **Panel 8 (ST7703, default)**: 640×480 @ 30 MHz (58.50 Hz stock timing default, 60.02 Hz alternate), matching the inspected stock `rf3536k3ka.dtb` initialization sequence byte for byte.
- **Panel 9 (NV3051D)**: 640×480 @ 23.04 MHz (60.00 Hz default; 59.97 Hz and 80.05 Hz alternates), selected automatically when the reported display ID matches `[30 52 01]`.

## Hardware notes

The stock `rf3536k3ka.dtb` (`f99a0884...`) omits `use-ext-amplifier`, so this tree enables `rk817-sound-simple` (`R36S-V20`, headphone jack detect on GPIO2_C6) using the default `gizlet-audio-jack` `Playback Mux` routing. Controls keep the `eeclone` 17-GPIO layout (`amux-en` GPIO2_B4, channel mapping `<2 3 1 0>`, `invert-absx` / `invert-absy`) and `SARADC2` volume ladder. `usb20_otg` runs in host mode with VBUS on GPIO3_A4 (`vcc_host`).

`root=PARTUUID=36335030-02` finds TF1 partition 2 regardless of whether internal eMMC enumerates as `mmcblk0`. [90-r36-v20-disks.rules](90-r36-v20-disks.rules) mounts TF2 (`ff380000.mmc`) at `/media/tf2` and any internal eMMC partitions (`ff390000.mmc`) read-only at `/media/emmc/p<number>`.

## Hardware acceptance

The board tree is built directly from the inspected stock `rf3536k3ka.dtb` card and cross-verified against `arkos.bsp.5.10` (`rk3326-hg36-linux.dts` / `rk3326-r36s-type1-panel1-linux.dts`) and `dArkOSRE-R36` `R36S-V20 2025-05-18` trees, and verified by Bazel device-tree, DCS digest, and boot-selection tests. Physical V20 cold boot remains to confirm:

1. `uboot.log` `hwrev`, `gizlet_adc0`, and `gizlet_emmc` (adjusting `detect` in `variant.bzl` if the measured `SARADC0` falls outside `v00`).
2. `gizlet.log` `display ID ...` and Panel 8 / Panel 9 rendering.
3. Speaker and headphone audio (switching to `rk817-sound-amplified` on GPIO3_A7 if the physical unit routes its speaker through an external amplifier).
