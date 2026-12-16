import hashlib
import subprocess


def _decode_panel_lines(dtb, fdt, node):
    encoded = fdt(dtb, node, "panel_description", "bx")
    return bytes(int(part, 16) for part in encoded.split()).rstrip(b"\0").decode().split("\0")


def _dcs_stream_sha256(init_lines):
    packets = bytearray()
    for line in init_lines:
        assert line.startswith("I seq="), line
        command, *delay = line.removeprefix("I seq=").split()
        data = bytes.fromhex(command)
        assert len(data) >= 1
        assert not delay or (len(delay) == 1 and delay[0].startswith("wait="))
        wait_ms = int(delay[0].removeprefix("wait="), 16) if delay else 0
        packet_type = 0x05 if len(data) == 1 else (0x15 if len(data) == 2 else 0x39)
        packets.extend((packet_type, wait_ms, len(data)))
        packets.extend(data)
    return hashlib.sha256(packets).hexdigest()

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
        ["/gizlet-usb-ports/port-otg", "label", "otg"],
        ["/gizlet-usb-ports/port-otg", "default-mode", "disabled"],
        ["/gizlet-usb-ports/port-otg", "internal-role", "wifi"],
        ["/gizlet-usb-ports/port-otg", "controllers", "ff300000.usb"],
        [_PMIC + "/regulators/LDO_REG9", "regulator-name", "vcc_wifi"],
        [_PMIC + "/regulators/LDO_REG9/regulator-state-mem", "regulator-on-in-suspend", ""],
        ["/r36-wifi-power", "compatible", "gameconsole,r36s-v30-wifi-power"],
        [_OTG_PHY, "status", "okay"],
        ["/usb@ff340000", "status", "okay"],
        ["/usb@ff350000", "status", "okay"],
    ],
    "links": [
        [_OTG, "phys", _OTG_PHY],
        [_PMIC, "vcc9-supply", _PMIC + "/regulators/BOOST"],
        ["/r36-wifi-power", "wifi-supply", _PMIC + "/regulators/LDO_REG9"],
        ["/r36-wifi-power", "vbus-supply", _PMIC + "/regulators/OTG_SWITCH"],
    ],
}


def check(dtb, fdt, check_device_tree):
    check_device_tree(dtb, _TREE)
    assert fdt(dtb, "/gizlet-usb-ports/port-otg", "modes", "s").split() == [
        "disabled",
        "host",
        "device",
    ]
    try:
        fdt(dtb, _OTG, "vbus-supply")
    except subprocess.CalledProcessError:
        pass
    else:
        raise AssertionError("vbus-supply should be removed from usb20_otg so r36-wifi-power owns OTG_SWITCH")
    try:
        fdt(dtb, _PMIC + "/regulators/OTG_SWITCH", "regulator-boot-on")
    except subprocess.CalledProcessError:
        pass
    else:
        raise AssertionError("regulator-boot-on should be absent on OTG_SWITCH so r36-wifi-power controls VBUS")
    assert fdt(dtb, "/", "compatible", "s").split()[0] == "gameconsole,r36s-v30"
    for opp, microvolt in [
        ("opp-600000000", "950000 950000 1350000"),
        ("opp-816000000", "1050000 1050000 1350000"),
        ("opp-1008000000", "1175000 1175000 1350000"),
        ("opp-1200000000", "1300000 1300000 1350000"),
        ("opp-1296000000", "1350000 1350000 1350000"),
        ("opp-1416000000", "1350000 1350000 1350000"),
    ]:
        assert fdt(dtb, f"/opp-table-0/{opp}", "opp-microvolt", "u") == microvolt
    assert fdt(dtb, "/opp-table-0/opp-600000000", "opp-suspend") == ""
    try:
        fdt(dtb, "/opp-table-0/opp-1416000000", "turbo-mode")
    except subprocess.CalledProcessError:
        pass
    else:
        raise AssertionError("opp-1416000000 should drop turbo-mode so boot.scr opt-in works immediately")
    for opp, microvolt in [
        ("opp-200000000", "950000"),
        ("opp-300000000", "975000"),
        ("opp-400000000", "1050000"),
        ("opp-480000000", "1125000"),
        ("opp-560000000", "1150000"),
    ]:
        assert fdt(dtb, f"/opp-table-1/{opp}", "opp-microvolt", "u") == microvolt
    for prop, expected in [
        ("cpu-default-mhz", "1296"),
        ("cpu-overclock-mhz", "1416"),
        ("cpu-active", "0"),
        ("gpu-default-mhz", "480"),
        ("gpu-overclock-mhz", "560"),
        ("gpu-active", "0"),
    ]:
        assert fdt(dtb, "/gizlet-overclock", prop, "u") == expected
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
    gpio0 = fdt(dtb, "/pinctrl/gpio@ff040000", "phandle", "u")
    assert fdt(dtb, _PMIC + "/charger", "dc_det-gpios", "u") == f"{gpio0} 11 0"
    assert fdt(dtb, "/pinctrl/pmic/dc-det", "phandle", "u") in fdt(dtb, _PMIC, "pinctrl-0", "u").split()
    panel = "/dsi@ff450000/panel@0"
    assert fdt(dtb, panel, "gizlet,r36s-display-probe") == ""
    assert fdt(dtb, panel, "gizlet,full-panel-init") == ""
    v30_lines = _decode_panel_lines(dtb, fdt, panel)
    assert v30_lines[:3] == [
        "G size=52,70 delays=2,1,20,120,20 format=rgb888 lanes=4 flags=0xe03",
        "M clock=29000 horizontal=640,46,2,44 vertical=480,165,2,14 default=1",
        "M clock=29000 horizontal=640,46,2,44 vertical=480,16,2,14",
    ]
    assert _dcs_stream_sha256(v30_lines[3:]) == "29bb3a98cbf8030f31200199be0805ffa9f5aca2629e5c30c80aed66f59a56bf"
    st7703 = panel + "/panel-profiles/st7703"
    assert bytes(int(b, 16) for b in fdt(dtb, st7703, "gizlet,display-ids", "bx").split()) == bytes([0x38, 0x21, 0x1F, 0x83, 0x12, 0xF1])
    st7703_desc = fdt(dtb, st7703, "panel_description", "s")
    assert "M clock=50000 horizontal=640,450,70,450 vertical=480,17,5,13 default=1" in st7703_desc
    assert "I seq=b9f11283" in st7703_desc
