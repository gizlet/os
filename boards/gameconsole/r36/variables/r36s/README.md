# R36S

The tested R36S reports `hwrev=r33s` and boots `r36s.dtb`. [ST7703 panel](panels/r36s-panel0.dtsi) · [NV3051D panel](panels/r36s-v30-panel4.dtsi)

The kernel reads the display ID with DCS `04` before it advertises the display modes. The ST7703 profile matches both IDs listed in the [ST7703 data sheet](https://files.pine64.org/doc/datasheet/pinephone/ST7703_DS_v01_20160128.pdf), `38 21 1F` in section 6.2.3 and `83 12 F1` in the command table. Boot falls back to the NV3051D profile when no ID matches. The detected ID and selected profile appear in `gizlet.log`. ST7703 auto-detection is unverified on physical hardware.

To add a panel, include its device-tree profile from `gizlet-r36s.dts`. Add a child under `panel-profiles` with one or more three-byte IDs in `gizlet,display-ids` and `panel_description` entries for the link, timing and full initialization sequence. The flash scripts use the same image for every profile.
