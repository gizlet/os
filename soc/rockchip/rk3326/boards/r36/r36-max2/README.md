# R36MAX2

The tested R36MAX2 reports `hwrev=rg351v` (`adc0=510`, `adc2=1020`, `emmc_mb=3776`, `lcd_rst=FL`, MIPI DSI `display ID 70 02 01`) with internal eMMC (`gizlet_emmc=yes`) and boots `r36max-1024.dtb`. [Panel profile](r36-max2-panel.dtsi)

The internal AIC8800DC enumerated as `a69c:88dc` and scanned nearby networks on the test card. Its Bluetooth interfaces are LE-only in hardware (usable with `btusb` for BLE gamepads and keyboards, not Classic/A2DP speakers). The production image packages the USB modules and firmware for both boards. On Max 2, `gizlet-usb-mode` explicitly switches `r36-usb-route` (`GPIO0_A7` mux + `vcc_host` VBUS) between `disabled` (default: mux LOW to internal AIC8800DC, VBUS off), `host` (mux HIGH to external OTG, 5 V VBUS on), and `device` (mux HIGH to external OTG, VBUS off, USB CDC-NCM gadget). On tested hardware, plugging a 5 V USB-A-to-C host cable into the OTG port physically drops the internal AIC8800DC until the OTG cable is unplugged. `iwd` stays decoupled from USB routing.

The amplified RK817 sound card uses I²S1. Both headphones and the external speaker amplifier take the codec's HP outputs. GPIO3_A7 enables the amplifier and GPIO2_C6 detects headphones. The jack service selects the HP playback mux and toggles the `Internal Speakers` switch on jack changes.

The Max profile comes from the `rk3326-evb-lp3-v12-linux.dtb` selected by the unit's factory `extlinux.conf`. It drives a four-lane DSI panel at 62 MHz, powers it on GPIO3_A3, and resets it on GPIO3_D3. The image test reconstructs the factory DCS packets from the built tree and checks their SHA-256, including order and delays. With the default framebuffer console, the tested Max showed the launcher and shutdown screen after brief corruption during cold boot. A subsequent test with `fbcon=map:1` and serial-only console output left the screen black.

The factory kernel's `ff_play` drives GPIO0_B7 high to run the motor and low to stop it. Its `jk_keys_poll` reads SARADC1 for both sticks. With select lines GPIO2_C0 and GPIO2_B7 in that order, physical levels `00`, `01`, `10`, and `11` select left Y, left X, right X, and right Y. Left X and right Y are inverted. The independent volume ladder uses SARADC2 and registers as `gpio-keys-vol` for the system volume service. The gamepad RGB LEDs use GPIO2_A2/A1/A0.

The R36MAX2 uses UART5 TX and RX for its serial console. GPIO3_A3 powers the panel, so the UART leaves CTS unclaimed. The factory battery profile specifies 2867 mAh, which matches the full-charge capacity reported by the tested unit's RK817 gauge.

Other boards share the `rg351v` ADC range (such as `R36S-V12` with 8 GB eMMC on `dtbs/r36s-v12.dtb`, and `G80C` / `G80CA`, which have no internal eMMC and boot `dtbs/g80c.dtb` when `gizlet_emmc=no`). Write a filename such as `r36max-1024.dtb` into `GIZLETBOOT/dtbs/selection.txt` (instead of `auto`) to select a board manually.
