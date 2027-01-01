# Powkiddy RGB10 Max 1

This profile targets the Powkiddy RGB10 Max 1 (`5"` 854×480 horizontal RK3326 handheld with a physically portrait 480×854 ST7701 panel mounted at `270°`, dual analog sticks, a single microSD slot, and a 4200 mAh battery). [Board tree](gizlet-rgb10max1.dts)

## Manual selection only

This profile has `detect = None` and is not selected automatically by U-Boot, because RGB10 Max 1 shares the Odroid Go Super ADC revision ladder with other RK3326 handhelds.

Select **Powkiddy RGB10 Max 1** in the Gizlet desktop app when flashing or configuring a card, or write `rgb10max1.dtb` into `GIZLETBOOT/dtbs/selection.txt`.

## Display panel and transparent rotation

- **Panel**: 5" `480×854` Sitronix ST7701 (`elida,kd50t048a`, `sitronix,st7701`) powered by `vcc_lcd` (`LDO_REG8`, 2.8 V), `GPIO3_PC0` reset (`GPIO_ACTIVE_HIGH` per `panel-sitronix-st7701.c`), `pwm1` (`25000 ns`) backlight on `vcc_bl` (`LDO_REG7`, 3.3 V), and DT `rotation = <270>`.
- **Kernel rotation**: `CONFIG_DRM_GIZLET_ROTATION` transparently exposes upright `854×480` landscape (`panel orientation = Normal`) to `/dev/fb0`, DRM apps, and `/dev/gizlet-osd`, using Rockchip RGA2 (`rga@ff480000`) hardware DMA rotation with automatic software fallback.

## Hardware notes

- **Controls**: 17-button `rocknix-singleadc-joypad` aligned to `r36s_Gamepad` (`0x0001:0x1188`) with 4-channel analog mux (`amux-channel-mapping = <0 1 2 3>`), dedicated physical FN key on `GPIO2_PA1` (`BTN_MODE`), and independent volume buttons on `GPIO3_PB1` (`VOL-`) / `GPIO3_PB4` (`VOL+`) with `autorepeat`.
- **Audio**: Direct RK817 `rk817_int` routing (`SPKO` speaker, `HPOL`/`HPOR` headphones with `GPIO2_PC6` jack detect).
- **USB OTG**: `&usb20_otg` with `usb-role-switch` (`role-switch-default-mode = "peripheral"`), `vbus-supply = <&vcc_host>` (`GPIO0_PB7`, `pwm0` disabled, `regulator-boot-on` / `regulator-always-on` removed), and `gizlet-usb-ports` exposing `disabled`, `host`, and `device`.
- **Storage, power, and LEDs**: Single TF1 slot (`&sdmmc`) locked to 3.3 V 50 MHz High-Speed (`no-1-8-v`, switchable `vcc_sd`), 4200 mAh battery with `r36-battery-common.dtsi` and `dc_det` on `GPIO0_PB3`, red charging LED (`GPIO0_PB5`) and blue status LED (`pwm3`).

## Hardware acceptance

Built from the verified factory RGB10 Max 1 DTB (`powkiddy,rgb10max1`) and validated by Bazel DTB, kernel rotation unit test, rootfs, and image tests. Final on-device confirmation of display rotation, stick calibration, and sleep/wake remains to be completed on physical hardware.
