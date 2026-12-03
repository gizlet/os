_PMIC = "/i2c@ff180000/pmic@20"

_OTG = "/usb@ff300000"

_OTG_PHY = "/syscon@ff2c0000/usb2phy@100/otg-port"

_TREE = {
    "properties": [
        ["/", "model", "Game Console R36S"],
        ["/dsi@ff450000/panel@0", "compatible", "rocknix,generic-dsi"],
        ["/dsi@ff450000/panel@0", "gizlet,r36s-display-probe", ""],
        ["/dsi@ff450000/panel@0/panel-profiles/st7703", "gizlet,display-ids", "56 33 31 131 18 241"],
        ["/aliases", "mmc1", "/mmc@ff370000"],
        ["/mmc@ff370000", "status", "okay"],
        ["/aliases", "serial2", "/serial@ff160000"],
        ["/serial@ff160000", "status", "okay"],
        [_OTG, "status", "okay"],
        [_OTG, "dr_mode", "host"],
        [_PMIC + "/regulators/LDO_REG9", "regulator-name", "vcc_wifi"],
        [_OTG_PHY, "status", "okay"],
        ["/usb@ff340000", "status", "okay"],
        ["/usb@ff350000", "status", "okay"],
    ],
    "links": [
        [_OTG, "phys", _OTG_PHY],
        [_PMIC, "vcc9-supply", _PMIC + "/regulators/BOOST"],
    ],
}


def check(dtb, fdt, check_device_tree):
    check_device_tree(dtb, _TREE)
