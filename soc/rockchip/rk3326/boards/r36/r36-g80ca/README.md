# Game Console G80C / G80CA (Clone Type 2)

This profile targets R36S/K36 clone mainboards in the `G80C` / `G80CA` family (`G80C-MB V1.1-20250319`, `G80CA-MB V1.2-20250422`, `G80CA-MB V1.2-20250423`, `G80CA-MB V1.3-20251212`, and `G80D-MB V1.0-20250609`), known in ArkOS4Clone as Clone Type 2 Without Amplifier. [Board tree](gizlet-g80c.dts) · [Panel 8 (ST7703)](g80c-panel8-st7703.dtsi) · [Panel 9 (NV3051D)](g80c-panel9-nv3051d.dtsi)

## Signal detection

Like R36MAX2 and R36S-V20, `G80C` / `G80CA` boards use the `rg351v` U-Boot branch, carry a single 1 GB LPDDR3 chip with no internal eMMC (`ff390000` disabled), and wire LCD reset to `GPIO3_PD3` (Clone Type 2) rather than `GPIO3_PB7` (Clone Type 1). U-Boot probes `mmc0` and the unpowered LCD reset pin bias on every revision except `r33s` (leaving R36S V30 untouched):

- `hwrev=rg351v` + `gizlet_emmc=yes` + `gizlet_emmc_size=4g` + `gizlet_lcd_rst=d3` selects `r36max-1024.dtb` (R36MAX2).
- `hwrev=rg351v` + `gizlet_emmc=yes` + `gizlet_emmc_size=8g` + `gizlet_lcd_rst=d3` selects `r36s-v12.dtb` (R36S-V12).
- `hwrev=rg351v` + `gizlet_emmc=no` + `gizlet_lcd_rst=d3` (`FL`) selects `g80c.dtb` (G80C / G80CA).
- `hwrev=rg351v` + `gizlet_emmc=no` + `gizlet_lcd_rst=b7` (`LF`) selects `r36s-v20.dtb` (R36S-V20).

`gizlet_emmc`, `gizlet_lcd_rst`, and compact `gizlet_diag` (`adc0`, `adc2`, `emmc_rc`, `emmc_mb`, and `lcd_rst`) are written to `uboot.log`. On a unit whose signals fall outside `rg351v` / `d3`, write `g80c.dtb` into `GIZLETBOOT/dtbs/selection.txt` to select `dtbs/g80c.dtb` directly.

## Display panels

G80C panels share four-lane MIPI DSI, power on GPIO3_A3, reset on GPIO3_D3, and `pwm1` backlight. Before DRM registers modes, the kernel reads the 3-byte display ID via MIPI DCS `0x04` (falling back to `0xDA` / `0xDB` / `0xDC`) and logs the result in `gizlet.log`. All profiles use 640×480 at 30 MHz.

| Display ID on G80C / G80CA | Panel | Refresh rate |
| --- | --- | --- |
| `35 52 02`, `40 00 03` and unmatched IDs | Panel 8 (ST7703, default) | 60.02 Hz `adjust` preferred, 58.50 Hz `origin` available |
| `fe 52 02` | Panel 8 (`st7703-fe5202`) | 58.50 Hz `origin` only |
| `30 52 01`, `30 52 02` | Panel 9 (`nv3051d`) | 59.97 Hz preferred, 80.05 Hz available |

A G80CA reporting `fe 52 02` showed vertical bands with the NV3051D profile. Its stock DTB specifies ST7703, the same 24 initialization commands and delays as Panel 8, and a single 58.50 Hz mode. The owner confirmed the display works with that profile. Look for `display ID fe 52 02 matched st7703-fe5202` in the boot log. The [R36S V30](../r36s-v30/README.md) uses NV3051D for the same ID.

## Hardware notes

The board uses the RK817 PMIC with its internal speaker output (`SPKO`, no external amplifier) and headphone jack detect on GPIO2_C6, so the default `gizlet-audio-jack` `Playback Mux` routing applies directly. There is no onboard Wi-Fi chip; `usb20_otg` (`port-otg`) defaults to `disabled` (0 V, `USB_ROLE_NONE`) so booting with a computer cable attached never back-feeds 5 V. Switch explicitly to `host` (hold `A` for 2 s in **Settings → USB** to enable 5 V VBUS via GPIO3_A4 `vcc_host` for external USB Wi-Fi, Ethernet, or Bluetooth adapters) or `device` (CDC-NCM computer mode).

Controls follow the `eeclone` 17-GPIO button layout (FN on GPIO3_B2, R2 on GPIO3_B4, L2 on GPIO3_B6), `SARADC2` volume ladder (`gpio-keys-vol`), and `SARADC1` dual analog sticks with `amux-en` on GPIO2_B3, channel mapping `<2 3 1 0>`, and `invert-absx` / `invert-absy`. The second TF slot (`ff380000.mmc`, CD on GPIO0_A2) mounts via [90-r36-g80c-disks.rules](90-r36-g80c-disks.rules).

## Hardware acceptance

This profile is assembled from cross-verified community device trees (`arkos.bsp.5.10` Clone Type 2 and `dArkOSRE-R36` G80C/G80CA DTBs) and verified by Bazel device-tree, DCS packet digest, and boot-selection tests. Cold boot on physical G80CA-MB V1.3 hardware confirmed U-Boot auto-selection (`hwrev=rg351v`, `adc0=509`, `adc2=1020`, `gizlet_emmc=no`, `lcd_rst=FL` → `gizlet_lcd_rst=d3` → `g80c.dtb`), Linux boot to Launcher with zero failed units, RK817 PMIC (`id=8175`), audio (`card0:G80C`), gamepad/volume inputs, and MIPI DSI ID `35 52 02` — whose working stock card DTBs (`rk3326-r36s-linux.dtb`, `rk3326-r36s-type2-linux.dtb`, and `arkos4clone-uboot.dtb`) confirmed it is Panel 8 (ST7703, `adjust` 60.02 Hz native mode) rather than Panel 9 (NV3051D). Visual confirmation on that `35 52 02` unit and full peripheral testing remain pending.
