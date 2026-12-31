# Powkiddy RGB10Max2

This profile targets the Powkiddy RGB10Max2 (`5"` 854×480 horizontal RK3326 handheld with a physically portrait 480×854 2-lane DSI ST7701S panel mounted at `270°`, dual analog sticks, a single microSD slot, and a 4200 mAh battery). [Board tree](gizlet-rgb10max2.dts) · [ST7701S panel](rgb10max2-panel-st7701s.dtsi)

## Manual selection only

This profile has `detect = None` and is not selected automatically by U-Boot, because RGB10Max2 reports `hwrev=v10-go3` (`adc0 ≈ 1020`) colliding with other RK3326 handhelds.

Select **Powkiddy RGB10Max2** in the Gizlet desktop app when flashing or configuring a card, or write `rgb10max2.dtb` into `GIZLETBOOT/dtbs/selection.txt`.

## Display panel and transparent rotation

- **Panel**: 5" `480×854` 2-lane MIPI DSI ST7701S (`27.5 MHz`, `494×928`, `flags=0xa03`), driven by `rocknix,generic-dsi` with `gizlet,full-panel-init`, `vcc_lcd` (`LDO_REG8`, 3.3 V), `GPIO3_PC0` reset (`GPIO_ACTIVE_LOW`), `pwm1` (`40000 ns`) backlight on `vcc_bl` (`LDO_REG7`, 3.3 V), and DT `rotation = <270>`. The 39-command (322-byte) DCS init sequence matches the verified factory `rk3326-rgb10max2-linux.dtb` byte for byte (verified by [verify.py](verify.py)). Runtime display ID probing is disabled because the panel returns `ff ff ff` on DCS ID reads.
- **Kernel rotation**: `CONFIG_DRM_GIZLET_ROTATION` transparently exposes upright `854×480` landscape (`panel orientation = Normal`) to `/dev/fb0`, DRM apps, and `/dev/gizlet-osd`, using Rockchip RGA2 (`rga@ff480000`) hardware DMA rotation with automatic software fallback.

## Hardware notes

- **Controls**: 17-button `rocknix-singleadc-joypad` aligned to `r36s_Gamepad` (`0x0001:0x1188`) with 4-channel analog mux (`amux-channel-mapping = <1 0 2 3>`, `invert-absx`, `invert-absy`, `invert-absrx`), left front `-` key (`GPIO3_PB1`) mapped to `BTN_MODE` for the Gizlet FN menu, and top volume keys on `GPIO2_PA0` (`VOL+`) / `GPIO2_PA1` (`VOL-`) with `autorepeat`.
- **Audio**: Direct RK817 `rk817_int` routing (`SPKO` speaker, `HPOL`/`HPOR` headphones with `GPIO2_PC6` jack detect).
- **USB OTG**: `&usb20_otg` with `usb-role-switch` (`role-switch-default-mode = "peripheral"`), `vbus-supply = <&vcc_host>` (`GPIO0_PB7`, `pwm0` disabled, `regulator-boot-on` / `regulator-always-on` removed), and `gizlet-usb-ports` exposing `disabled`, `host`, and `device`.
- **Storage, power, and LEDs**: Single TF1 slot (`&sdmmc`) locked to 3.3 V 50 MHz High-Speed (`no-1-8-v`, switchable `vcc_sd`), 4200 mAh battery with `r36-battery-common.dtsi` and `dc_det` on `GPIO0_PB3`, and red charging LED (`GPIO0_PB5`).

## Hardware acceptance

Built from the verified factory RGB10Max2 DTB and real hardware bring-up logs (confirming 2-lane DSI `flags=0xa03`, `display ID ff ff ff`, and `rk817_int` audio routing) and validated by Bazel DTB, DCS digest, kernel rotation unit test, rootfs, and image tests. Final on-device confirmation of kernel RGA2 rotation, stick directions, and sleep/wake remains to be completed on physical hardware.
