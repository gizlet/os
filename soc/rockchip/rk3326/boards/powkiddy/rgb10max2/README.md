# Powkiddy RGB10Max2

This profile targets the Powkiddy RGB10Max2 (`5"` 854×480 horizontal RK3326 handheld with a physically portrait 480×854 2-lane DSI ST7701S panel mounted at `270°`, dual analog sticks, 18-button joypad, onboard RTL8723BU Wi-Fi/BT behind an internal USB hub, a single microSD slot, and a 4200 mAh battery). [Board tree](gizlet-rgb10max2.dts) · [ST7701S panel](rgb10max2-panel-st7701s.dtsi)

## Manual selection only

This profile has `detect = None` and is not selected automatically by U-Boot, because RGB10Max2 reports `hwrev=v10-go3` (`adc0=79`, shared with ODROID-GO Super / RGB10 Max 1).

Select **Powkiddy RGB10Max2** in the Gizlet desktop app when flashing or configuring a card, or write `rgb10max2.dtb` into `GIZLETBOOT/dtbs/selection.txt`.

Verified physical cold-boot `uboot.log` v2 fingerprint (`Gizlet OS v0.43.17-dev.339`):

- `hwrev=v10-go3`, `dtb_name=rk3326-odroidgo3-linux.dtb`, `soc=px30`, `ram_mb=1024`, `pmic_id=8174(rk817@0x20)`, `emmc=no(rc=init:-95)`
- `i2c0_addrs=0x20`, `i2c1_addrs=none`, `i2c2_addrs=no-pullup`
- `adc0=79`, `adc1=493`, `adc2=1023`, `gizlet_lcd_rst=unknown` (`lcd_rst=FF`)

## Display panel and transparent rotation

- **Panel**: 5" `480×854` 2-lane MIPI DSI ST7701S (`27.5 MHz`, `494×928`, `flags=0xa03`), driven by `rocknix,generic-dsi` with `gizlet,full-panel-init`, `vcc_lcd` (`LDO_REG8`, 3.3 V), `GPIO3_PC0` reset (`GPIO_ACTIVE_LOW`), `pwm1` (`40000 ns`) backlight on `vcc_bl` (`LDO_REG7`, 3.3 V), and DT `rotation = <270>`. The 39-command (322-byte) DCS init sequence matches the verified factory `rk3326-rgb10max2-linux.dtb` byte for byte (verified by [verify.py](verify.py)). Runtime display ID probing is disabled because the panel returns `ff ff ff` on DCS ID reads.
- **Kernel rotation**: `CONFIG_DRM_GIZLET_ROTATION` transparently exposes upright `854×480` landscape (`panel orientation = Normal`) to `/dev/fb0`, DRM apps, and `/dev/gizlet-osd`, using Rockchip RGA2 (`rga@ff480000`) hardware DMA rotation with automatic software fallback.

## Hardware notes

- **Controls**: 18-button `rocknix-singleadc-joypad` aligned to `r36s_Gamepad` (`0x0001:0x1188`) with 4-channel analog mux (`amux-channel-mapping = <1 0 2 3>`, `invert-absx`, `invert-absy`, `invert-absrx`), left front `-` key (`GPIO3_PB1`) mapped to `BTN_MODE` for the Gizlet FN menu, right front `+` key (`GPIO3_PB4`) mapped to `BTN_TRIGGER_HAPPY1` (`inputd` configurable F1 key), physical stacked shoulder trigger mapping (`GPIO3_PB2`=L1, `GPIO2_PA6`=L2, `GPIO3_PB7`=R1, `GPIO2_PA7`=R2), and top volume keys on `GPIO2_PA0` (`VOL+`) / `GPIO2_PA1` (`VOL-`) with `autorepeat`.
- **Audio**: Direct RK817 `rk817_int` routing (`SPKO` speaker, `HPOL`/`HPOR` headphones with `GPIO2_PC6` jack detect).
- **Internal USB hub & wireless**: `&usb20_otg` (`ff300000.usb`) runs in fixed `host` mode (`&u2phy_otg` enabled, `usb-role-switch` removed, `gizlet-usb-ports` exposing fixed `modes = "host"` without `internal-role`) with `vbus-supply = <&vcc_host>` (`GPIO0_PB7`, `pwm0` disabled, `regulator-boot-on` retained, `regulator-always-on` removed), feeding the internal 4-port GL850G USB 2.0 hub (`05e3:0608`), onboard Realtek RTL8723BU Wi-Fi/BT combo (`0bda:b720`, `rtl8xxxu` + `btusb`), and external OTG port. `LDO_REG9` and unused EHCI/OHCI (`ff340000` / `ff350000`) remain disabled.
- **Storage, power, and LEDs**: Single TF1 slot (`&sdmmc`) locked to 3.3 V 50 MHz High-Speed (`no-1-8-v`, switchable `vcc_sd`), 4200 mAh battery with `r36-battery-common.dtsi` and `dc_det` on `GPIO0_PB3`, and red charging LED (`GPIO0_PB5`).

## Hardware acceptance

- **Verified on hardware (`v0.43.3` / `v0.43.17-dev.339`)**: Cold-boot `uboot.log` v2 fingerprint (`hwrev=v10-go3`, `adc0=79`), 270° kernel RGA2 transparent landscape display (`854×480@60`, 322-byte DCS digest), internal GL850G hub (`05e3:0608`) and RTL8723BU (`0bda:b720`) Wi-Fi (`rtl8xxxu`, sustained >20 min after `LDO_REG9` disabled at 31.7 s) + Bluetooth (`btusb` / `hci0`), `rk817_int` audio, TF1 storage, and zero failed systemd units.
- **Pending hardware retest**: Final 18-key verification (`GPIO3_PB1` `-` FN, `GPIO3_PB4` `+` F1, and stacked L1/L2 + R1/R2), battery-only cold boot + charger plug/unplug, sleep/wake recovery, and left-stick deadzone tuning.
