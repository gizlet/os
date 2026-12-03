# R36MAX2

The tested R36MAX2 reports `hwrev=rg351v` and boots `r36max-1024.dtb`. [Panel profile](panels/r36-max2-panel.dtsi)

The Max profile comes from the `rk3326-evb-lp3-v12-linux.dtb` selected by the unit's factory `extlinux.conf`. It drives a four-lane DSI panel at 62 MHz, powers it on GPIO3_A3, and resets it on GPIO3_D3. The image test reconstructs the factory DCS packets from the built tree and checks their SHA-256, including order and delays. With the default framebuffer console, the tested Max showed the launcher and shutdown screen after brief corruption during cold boot. A subsequent test with `fbcon=map:1` and serial-only console output left the screen black.

The factory kernel's `ff_play` drives GPIO0_B7 high to run the motor and low to stop it. Its `jk_keys_poll` reads SARADC1 for both sticks. With select lines GPIO2_C0 and GPIO2_B7 in that order, physical levels `00`, `01`, `10`, and `11` select left Y, left X, right X, and right Y. Left X and right Y are inverted. The independent volume ladder uses SARADC2 and registers as `gpio-keys-vol` for the system volume service. The gamepad RGB LEDs use GPIO2_A2/A1/A0.

The R36MAX2 uses UART5 TX and RX for its serial console. GPIO3_A3 powers the panel, so the UART leaves CTS unclaimed. The factory battery profile specifies 2867 mAh, which matches the full-charge capacity reported by the tested unit's RK817 gauge.

Other boards can share the `rg351v` ADC range. On a unit in that range which needs the original R36S display, place an empty `force-r36s` file on `GIZLETBOOT`. The stock label describes a voltage range. Additional panel variants need a verified hardware identifier before they can share that range automatically.
