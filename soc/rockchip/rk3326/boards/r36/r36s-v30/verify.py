import subprocess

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
        [_OTG, "dr_mode", "otg"],
        [_OTG, "usb-role-switch", ""],
        [_OTG, "role-switch-default-mode", "peripheral"],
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
    try:
        fdt(dtb, _PMIC + "/regulators/OTG_SWITCH", "regulator-boot-on")
    except subprocess.CalledProcessError:
        pass
    else:
        raise AssertionError("regulator-boot-on should be absent on OTG_SWITCH so OTG role switch controls VBUS")
    assert fdt(dtb, "/", "compatible", "s").split()[0] == "gameconsole,r36s-v30"
    for reg in ("LDO_REG5", "LDO_REG6"):
        node = f"{_PMIC}/regulators/{reg}"
        assert fdt(dtb, node, "regulator-min-microvolt", "u") == "3300000"
        assert fdt(dtb, node, "regulator-max-microvolt", "u") == "3300000"
        assert fdt(dtb, node + "/regulator-state-mem", "regulator-on-in-suspend") == ""
        assert fdt(dtb, node + "/regulator-state-mem", "regulator-suspend-microvolt", "u") == "3300000"
    assert fdt(dtb, _PMIC + "/regulators/LDO_REG6", "regulator-always-on") == ""
    for mmc in ("/mmc@ff370000", "/mmc@ff380000"):
        assert fdt(dtb, mmc, "max-frequency", "u") == "50000000"
        assert fdt(dtb, mmc, "no-1-8-v") == ""
        assert fdt(dtb, mmc, "disable-wp") == ""
        for prop in ("sd-uhs-sdr12", "sd-uhs-sdr25", "sd-uhs-sdr50", "sd-uhs-sdr104"):
            try:
                fdt(dtb, mmc, prop)
            except subprocess.CalledProcessError:
                pass
            else:
                raise AssertionError(f"{prop} should be removed on {mmc}")
    assert fdt(dtb, "/battery", "charge-full-design-microamp-hours", "u") == "3400000"
    description = fdt(dtb, "/dsi@ff450000/panel@0", "panel_description", "s")
    assert "M clock=58870 horizontal=640,300,202,300 vertical=480,17,12,13 default=1" in description
    assert "I seq=ff30 I seq=ff52 I seq=ff01" in description
    assert fdt(dtb, "/dsi@ff450000/panel@0", "gizlet,r36s-display-probe") == ""
    st7703 = "/dsi@ff450000/panel@0/panel-profiles/st7703"
    assert bytes(int(b, 16) for b in fdt(dtb, st7703, "gizlet,display-ids", "bx").split()) == bytes([0x38, 0x21, 0x1F, 0x83, 0x12, 0xF1])
    st7703_desc = fdt(dtb, st7703, "panel_description", "s")
    assert "M clock=50000 horizontal=640,450,70,450 vertical=480,17,5,13 default=1" in st7703_desc
    assert "I seq=b9f11283" in st7703_desc
