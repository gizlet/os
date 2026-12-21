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
        ["/", "model", "Powkiddy RGB10X"],
        ["/dsi@ff450000/panel@0", "compatible", "rocknix,generic-dsi"],
        ["/aliases", "mmc0", "/mmc@ff370000"],
        ["/aliases", "mmc1", "/mmc@ff380000"],
        ["/mmc@ff370000", "status", "okay"],
        ["/mmc@ff380000", "status", "okay"],
        ["/aliases", "serial2", "/serial@ff160000"],
        ["/serial@ff160000", "status", "okay"],
        [_OTG, "status", "okay"],
        [_OTG, "dr_mode", "otg"],
        [_OTG, "usb-role-switch", ""],
        [_OTG, "role-switch-default-mode", "peripheral"],
        [_OTG_PHY, "status", "okay"],
        ["/gizlet-usb-ports/port-otg", "label", "otg"],
        ["/gizlet-usb-ports/port-otg", "default-mode", "disabled"],
        ["/gizlet-usb-ports/port-otg", "controllers", "ff300000.usb"],
        ["/retrogame_joypad_s2_f1", "compatible", "rocknix-singleadc-joypad"],
        ["/retrogame_joypad_s2_f1", "joypad-name", "r36s_Gamepad"],
        ["/rk817-sound", "simple-audio-card,name", "rk817_int"],
    ],
    "links": [
        [_OTG, "phys", _OTG_PHY],
        [_OTG, "vbus-supply", "/regulator-vcc-host"],
        ["/dsi@ff450000/panel@0", "vdd-supply", _PMIC + "/regulators/LDO_REG8"],
        ["/dsi@ff450000/panel@0", "iovcc-supply", _PMIC + "/regulators/LDO_REG8"],
    ],
}


def check(dtb, fdt, check_device_tree):
    check_device_tree(dtb, _TREE)
    assert fdt(dtb, "/", "compatible", "s").split()[0] == "powkiddy,rk3326-rgb10x"
    assert fdt(dtb, "/gizlet-usb-ports/port-otg", "modes", "s").split() == [
        "disabled",
        "host",
        "device",
    ]
    for prop in ("regulator-boot-on", "regulator-always-on"):
        try:
            fdt(dtb, "/regulator-vcc-host", prop)
        except subprocess.CalledProcessError:
            pass
        else:
            raise AssertionError(f"{prop} should be absent on /regulator-vcc-host for safe 0 V boot")

    assert fdt(dtb, "/retrogame_joypad_s2_f1/mode", "linux,code", "u") == "316"
    assert fdt(dtb, "/retrogame_joypad_s2_f1", "joypad-vendor", "u") == "1"
    assert fdt(dtb, "/retrogame_joypad_s2_f1", "joypad-product", "u") == "4488"
    assert fdt(dtb, "/retrogame_joypad_s2_f1", "joypad-revision", "u") == "392"
    assert fdt(dtb, "/retrogame_joypad_s2_f1", "invert-absx") == ""
    assert fdt(dtb, "/retrogame_joypad_s2_f1", "invert-absy") == ""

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

    assert fdt(dtb, "/battery", "charge-full-design-microamp-hours", "u") == "2800000"
    gpio0 = fdt(dtb, "/pinctrl/gpio@ff040000", "phandle", "u")
    assert fdt(dtb, _PMIC + "/charger", "dc_det-gpios", "u") == f"{gpio0} 11 0"
    assert fdt(dtb, "/pinctrl/pmic/dc-det", "phandle", "u") in fdt(dtb, _PMIC, "pinctrl-0", "u").split()

    panel = "/dsi@ff450000/panel@0"
    assert fdt(dtb, panel, "gizlet,r36s-display-probe") == ""
    assert fdt(dtb, panel, "gizlet,full-panel-init") == ""
    lines = _decode_panel_lines(dtb, fdt, panel)
    assert lines[:2] == [
        "G size=70,57 delays=2,150,20,20,20 format=rgb888 lanes=4 flags=0xa03",
        "M clock=24150 horizontal=640,40,2,80 vertical=480,18,2,4 default=1",
    ]
    assert _dcs_stream_sha256(lines[2:]) == "898050fc65d1f2662e2a025d109129624ec19bef4f3df6f70e0d382887264211"

    st7703 = panel + "/panel-profiles/st7703"
    assert bytes(int(b, 16) for b in fdt(dtb, st7703, "gizlet,display-ids", "bx").split()) == bytes([
        0x38, 0x21, 0x1F,
        0x83, 0x12, 0xF1,
    ])
    st7703_lines = _decode_panel_lines(dtb, fdt, st7703)
    assert st7703_lines[:2] == [
        "G size=52,70 delays=20,96,20,120,20 format=rgb888 lanes=4 flags=0xa03",
        "M clock=50000 horizontal=640,450,70,450 vertical=480,17,5,13 default=1",
    ]
    assert _dcs_stream_sha256(st7703_lines[2:]) == "c0b3d8d711c85d52b43925a1f532f13f56a08b6ce0800b291d263f0aa37af791"

    assert fdt(dtb, "/gizlet-audio", "speaker-headroom-default-db", "u") == "2"
    assert fdt(dtb, "/gizlet-audio", "speaker-headroom-stock-min-db", "u") == "2"
    assert fdt(dtb, "/gizlet-audio", "speaker-headroom-min-db", "u") == "0"
    assert fdt(dtb, "/gizlet-audio", "speaker-boost-default-db", "u") == "8"
    assert fdt(dtb, "/gizlet-audio", "speaker-boost-stock-max-db", "u") == "8"
    assert fdt(dtb, "/gizlet-audio", "speaker-boost-max-db", "u") == "12"
