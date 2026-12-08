_PMIC = "/i2c@ff180000/pmic@20"

_OTG = "/usb@ff300000"

_OTG_PHY = "/syscon@ff2c0000/usb2phy@100/otg-port"

_TREE = {
    "properties": [
        ["/", "model", "Game Console R36S V30"],
        ["/dsi@ff450000/panel@0", "compatible", "rocknix,generic-dsi"],
        ["/aliases", "mmc1", "/mmc@ff370000"],
        ["/mmc@ff370000", "status", "okay"],
        ["/aliases", "serial2", "/serial@ff160000"],
        ["/serial@ff160000", "status", "okay"],
        [_OTG, "status", "okay"],
        [_OTG, "dr_mode", "host"],
        [_PMIC + "/regulators/LDO_REG9", "regulator-name", "vcc_wifi"],
        ["/r36-wifi-power", "compatible", "gameconsole,r36s-v30-wifi-power"],
        [_OTG_PHY, "status", "okay"],
        ["/usb@ff340000", "status", "okay"],
        ["/usb@ff350000", "status", "okay"],
    ],
    "links": [
        [_OTG, "phys", _OTG_PHY],
        [_PMIC, "vcc9-supply", _PMIC + "/regulators/BOOST"],
        ["/r36-wifi-power", "wifi-supply", _PMIC + "/regulators/LDO_REG9"],
    ],
}


def check(dtb, fdt, check_device_tree):
    check_device_tree(dtb, _TREE)
    assert fdt(dtb, "/", "compatible", "s").split()[0] == "gameconsole,r36s-v30"
    description = fdt(dtb, "/dsi@ff450000/panel@0", "panel_description", "s")
    assert "M clock=58870 horizontal=640,300,202,300 vertical=480,17,12,13 default=1" in description
    assert "I seq=ff30 I seq=ff52 I seq=ff01" in description
