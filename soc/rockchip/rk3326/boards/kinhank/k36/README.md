# Kinhank K36 (Clone Type 1 With Amplifier)

This profile targets Kinhank K36 boards in the Clone Type 1 With Amplifier family (`GPIO0_PB5` LCD power, `GPIO3_PB7` LCD reset, `GPIO2_PB4` joypad `amux-en`, external speaker amplifier on `GPIO3_PA7`, no internal eMMC). [Board tree](gizlet-k36.dts) · [Panel 8 (ST7703)](k36-panel8-st7703.dtsi) · [Panel 9 (NV3051D)](k36-panel9-nv3051d.dtsi)

## Manual selection only

This profile has `detect = None` and is not selected automatically by U-Boot, because its Clone Type 1 wiring (`GPIO3_PB7` LCD reset, no internal eMMC) overlaps with [R36S V20](../../r36/r36s-v20/README.md) under the current three-stage hardware signals and no physical K36 cold-boot `uboot.log` has been captured yet.

Select **Kinhank K36** in the Gizlet desktop app when flashing or configuring a card, or write `k36.dtb` into `GIZLETBOOT/dtbs/selection.txt`.

## Display panels

Both Clone Type 1 display variants share four-lane MIPI DSI, power on `GPIO0_PB5` (`vcc18_lcd0`), reset on `GPIO3_PB7`, and `pwm1` backlight. Before DRM registers modes, the kernel probes MIPI DCS `0x04` (falling back to `0xDA` / `0xDB` / `0xDC`):

- **Panel 8 (ST7703, default)**: 640×480 @ 30 MHz (58.50 Hz stock timing default, 60.02 Hz alternate), matching the community K36 DTB and R36S-V20 Panel 8 initialization sequence byte for byte.
- **Panel 9 (NV3051D)**: 640×480 @ 30 MHz (`flags=0xe03`, 59.97 Hz default, 80.05 Hz alternate), selected automatically when the reported display ID matches `[30 52 01]`, `[30 52 02]`, or `[fe 52 02]`.

## Hardware notes

Compared to [R36S V20](../../r36/r36s-v20/README.md), this profile enables `rk817-sound-amplified` (`K36`) with the external speaker amplifier on `GPIO3_PA7` fed from RK817 `SPKO` (no separate `Internal Speakers` pin switch, so the default `gizlet-audio-jack` `Playback Mux` routing switches between `SPK` and `HP` while gating `GPIO3_PA7`), inverts both left and right analog sticks (`invert-absx`, `invert-absy`, `invert-absrx`, `invert-absry`), sets battery capacity to 3000 mAh with the shared LiPo OCV table, and includes the shared RK3326 `r36-opp-common.dtsi` (defaulting to fixed `1008 MHz` CPU / `480 MHz` GPU with customizable `[min, max]` ranges applied by `gizlet_freq`).

Both card slots (`&sdmmc` and `&sdio`) are locked to 3.3 V 50 MHz High-Speed (`no-1-8-v`), unpopulated `&emmc` is disabled, `&uart5` (`uart5_xfer`) remains enabled for `/dev/console`, and `&usb20_otg` runs in `otg` mode with `usb-role-switch` and `vcc_host` (`GPIO3_PA4`). [90-r36-k36-disks.rules](90-r36-k36-disks.rules) mounts TF2 (`ff380000.mmc`) at `/media/tf2`.

## Hardware acceptance

This profile is a community-derived adaptation rebuilt cleanly on `rk3326-gameconsole-eeclone.dts` and verified by Bazel device-tree, DCS digest, rootfs, and boot-selection tests. Physical Kinhank K36 acceptance — in particular verifying speaker/headphone jack routing (`SPKO` vs `HPOL/HPOR`), OTG VBUS (`GPIO3_PA4` vs RK817 `OTG_SWITCH`), right-stick axis directions, and cold-boot `uboot.log` fingerprints for future auto-detection — remains to be completed on hardware.
