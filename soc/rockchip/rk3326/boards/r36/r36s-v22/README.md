# Game Console R36S V22

This profile targets the **Game Console R36S V22** RK3326 motherboard revision (including the purple-translucent green-LED batch with an onboard `1a40:0101` FE1.1s 4-port USB 2.0 hub on `ff300000.usb` and no onboard Wi-Fi). [Board tree](gizlet-r36s-v22.dts) · [Panel 4 NV3051D](../../common/r36s-panel4-nv3051d.dtsi) · [Panel 0 ST7703](../../common/r36s-panel0-st7703.dtsi) · [Disk rule](90-r36s-v22-disks.rules)

## Boot selection

This profile has `detect = None` and is selected manually, because R36S V22 reports `hwrev=r33s` and `pmic_id=8175`, colliding directly with the standard R36S V30 (`r36s-v30.dtb`).

Select **R36S V22** in the Gizlet desktop app when flashing or configuring a card, or write `r36s-v22.dtb` into `GIZLETBOOT/dtbs/selection.txt`.

Observed stock DTB (`rk3326-r35s-linux.dtb`) and cold-boot fingerprints:

- `model = "Game Console R36S V22"`, `hwrev=r33s`, `pmic_id=8175`, `ram_mb=1024`, `gpio0_safe=B7:H`
- Display: `dsi_probe=fe 52 02`, `reset=GPIO3_PC0`, `LDO7=3.3V` (`vcc_bl`), `LDO8=2.8V` (`vcc_lcd`)
- Controls & audio: `amux-en=GPIO3_PB5`, direct RK817 `SPKO` (`rk817_int`, no external amplifier)

## Hardware differences from R36S V30

- **USB OTG 5 V VBUS (`GPIO0_PB7`)**: Unlike R36S V30 (which uses RK817 `OTG_SWITCH` and maps `GPIO0_PB7` to `&pwm0` rumble), R36S V22 routes external OTG 5 V VBUS through `/regulator-vcc-host` gated by `GPIO0_PB7` (`GPIO_ACTIVE_HIGH`, fed from RK817 `BOOST`). This tree disables `&pwm0`, removes `pwms`/`pwm-names` from `&joypad`, removes unused `&otg_switch`, omits `LDO_REG9`/`r36-wifi-power`, and binds `vbus-supply = <&vcc_host>` directly on `&usb20_otg` without `regulator-boot-on`/`regulator-always-on` so cold boot stays at 0 V.
- **USB port modes (`disabled` / `host`)**: Because the onboard `1a40:0101` hub sits upstream on `ff300000.usb`, `/gizlet-usb-ports/port-otg` exposes `disabled` (default, 0 V) and `host` (5 V VBUS for external USB Wi-Fi adapters, mice, keyboards, and drives) without `device` mode.
- **Display, storage, battery, and clocks**: Shares the verified Panel 4 NV3051D (`fe 52 02`) + Panel 0 ST7703 (`38 21 1f` / `83 12 f1`) MIPI DSI probe profiles in `boards/common/`, locks both TF1 (`&sdmmc`) and TF2 (`&sdio`, `/media/tf2` via [90-r36s-v22-disks.rules](90-r36s-v22-disks.rules)) to 3.3 V 50 MHz High-Speed (`no-1-8-v`, `vcc_sd` `regulator-always-on`), and includes `r36-battery-common.dtsi` (3400 mAh, `dc_det` `GPIO0_PB3`) and `r36-opp-common.dtsi` (fixed 1008 MHz CPU / 480 MHz GPU baseline).
