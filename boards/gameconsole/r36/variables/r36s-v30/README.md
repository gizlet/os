# R36S V30

The tested V30 reports `hwrev=r33s` and uses a four-lane NV3051D panel. Its device tree configures the panel directly, controls onboard USB Wi-Fi (`0bda:0179`) power through RK817 LDO9 (`vcc_wifi`) via `r36s-v30-wifi-power`, and describes the second TF slot. Because the onboard RTL8188EU shares `usb20_otg` with the external OTG port, stopping `iwd` powers LDO9 down so external OTG Bluetooth adapters or combo modules can use the bus, and starting `iwd` leaves LDO9 off when an external wireless adapter (such as ESP32-S31 ESP-Hosted) is already attached on OTG. [Board tree](gizlet-r36s-v30.dts) · [Panel](r36s-v30-panel.dtsi) · [Disk rule](90-r36s-v30-disks.rules)

The TF1 image keeps the boot filename `r36s.dtb` and the `force-r36s` override for compatibility with existing cards. The V30 tree also serves as the fallback for unknown board revisions.
