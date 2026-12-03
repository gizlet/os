# R36S V30

The tested V30 reports `hwrev=r33s` and uses a four-lane NV3051D panel. Its device tree configures the panel directly, powers the onboard USB Wi-Fi from RK817 LDO9 and describes the second TF slot. [Board tree](gizlet-r36s-v30.dts) · [Panel](panels/r36s-v30-panel.dtsi) · [Disk rule](90-r36s-v30-disks.rules)

The TF1 image keeps the boot filename `r36s.dtb` and the `force-r36s` override for compatibility with existing cards. The V30 tree also serves as the fallback for unknown board revisions.
