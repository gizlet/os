"""Validate the DC35V tree extracted from the RK3326 card."""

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


def _assert_absent(dtb, fdt, node, prop=None):
    try:
        if prop is None:
            fdt(dtb, node, "compatible")
        else:
            fdt(dtb, node, prop)
    except subprocess.CalledProcessError:
        return
    raise AssertionError(f"expected {node} {prop or '(node)'} to be absent")


def check(dtb, fdt, check_device_tree):
    panel = "/dsi@ff450000/panel@0"
    pad = "/rocknix-singleadc-joypad"
    tf, radio, emmc = "/mmc@ff370000", "/mmc@ff380000", "/mmc@ff390000"
    check_device_tree(dtb, {
        "properties": [
            ["/", "model", "XiFan DC35V"],
            ["/aliases", "mmc0", emmc],
            ["/aliases", "mmc1", tf],
            ["/aliases", "mmc2", radio],
            ["/aliases", "serial2", "/serial@ff160000"],
            [tf, "no-1-8-v", ""],
            [tf, "disable-wp", ""],
            [radio, "non-removable", ""],
            [radio, "rockchip,rk915-sdio", ""],
            [radio, "no-sd", ""],
            [radio, "no-mmc", ""],
            [radio + "/wifi@1", "interrupt-names", "host-wake"],
            [emmc, "non-removable", ""],
            [emmc, "no-sdio", ""],
            [emmc, "no-sd", ""],
            [panel, "compatible", "rocknix,generic-dsi"],
            [panel, "gizlet,r36s-display-probe", ""],
            [panel, "gizlet,full-panel-init", ""],
            [pad, "joypad-name", "r36s_Gamepad"],
            ["/vibrator", "compatible", "gpio-vibrator"],
            ["/rk817-sound", "simple-audio-card,name", "DC35V"],
            ["/rk817-sound", "simple-audio-card,pin-switches", "Internal Speakers"],
            ["/gizlet-usb-ports/port-otg", "label", "otg"],
            ["/gizlet-usb-ports/port-otg", "default-mode", "disabled"],
            ["/usb@ff300000", "dr_mode", "otg"],
            ["/usb@ff300000", "usb-role-switch", ""],
            ["/usb@ff300000", "role-switch-default-mode", "peripheral"],
        ],
        "links": [
            [radio, "mmc-pwrseq", "/sdio-pwrseq"],
            [panel, "vdd-supply", "/vcc18-lcd0"],
            [panel, "iovcc-supply", "/vcc18-lcd0"],
            ["/rk817-sound", "simple-audio-card,aux-devs", "/audio-amplifier"],
            ["/usb@ff300000", "vbus-supply", "/vcc_host"],
        ],
    })
    assert fdt(dtb, "/", "compatible", "s").split()[0] == "xifan,dc35v"
    for node in (tf, radio, emmc, pad, "/dsi@ff450000", "/serial@ff160000"):
        assert fdt(dtb, node, "status") == "okay", node
    assert fdt(dtb, "/gizlet-usb-ports/port-otg", "modes", "s").split() == ["disabled", "host", "device"]
    assert fdt(dtb, "/gizlet-usb-ports/port-otg", "controllers", "s").split() == ["ff300000.usb"]

    # Ensure unsafe boot-on OTG power, legacy SDIO flag, UHS-I modes, debug shell,
    # and obsolete adc-keys / rumble-gpio bindings are stripped.
    _assert_absent(dtb, fdt, "/chosen", "systemd.debug_shell")
    _assert_absent(dtb, fdt, "/adc-keys")
    _assert_absent(dtb, fdt, pad, "rumble-gpio")
    _assert_absent(dtb, fdt, radio, "supports-rk912")
    _assert_absent(dtb, fdt, emmc, "mmc-hs200-1_8v")
    for prop in ("regulator-boot-on", "regulator-always-on"):
        _assert_absent(dtb, fdt, "/vcc_host", prop)
    for prop in ("sd-uhs-sdr12", "sd-uhs-sdr25", "sd-uhs-sdr50", "sd-uhs-sdr104"):
        _assert_absent(dtb, fdt, tf, prop)

    for reg in ("LDO_REG5", "LDO_REG6"):
        path = f"/i2c@ff180000/pmic@20/regulators/{reg}"
        assert fdt(dtb, path, "regulator-min-microvolt", "u") == "3300000"
        assert fdt(dtb, path, "regulator-max-microvolt", "u") == "3300000"
    _assert_absent(dtb, fdt, "/i2c@ff180000/pmic@20/regulators/LDO_REG6", "regulator-always-on")

    assert fdt(dtb, tf, "max-frequency", "u") == "50000000"
    assert fdt(dtb, radio, "bus-width", "u") == "4"
    assert fdt(dtb, emmc, "bus-width", "u") == "8"
    assert fdt(dtb, pad, "amux-channel-mapping", "u") == "3 2 0 1"
    assert fdt(dtb, pad + "/sw11", "linux,code", "u") == "316"
    for node, prop, address, pin, polarity in (
        (panel, "reset-gpios", "ff270000", 27, 1),
        ("/sdio-pwrseq", "reset-gpios", "ff040000", 2, 1),
        ("/vibrator", "enable-gpios", "ff040000", 15, 0),
    ):
        gpio = fdt(dtb, f"/pinctrl/gpio@{address}", "phandle", "u")
        assert fdt(dtb, node, prop, "u") == f"{gpio} {pin} {polarity}", (node, prop)

    saradc = fdt(dtb, "/saradc@ff288000", "phandle", "u")
    volume = "/gpio-keys-vol"
    assert fdt(dtb, volume, "compatible") == "adc-keys"
    assert fdt(dtb, volume, "io-channels", "u") == f"{saradc} 2"
    assert fdt(dtb, volume, "autorepeat") == ""
    for child, code, threshold in (("button-vol-up", 115, 15000), ("button-vol-down", 114, 280000)):
        assert fdt(dtb, f"{volume}/{child}", "linux,code", "u") == str(code)
        assert fdt(dtb, f"{volume}/{child}", "press-threshold-microvolt", "u") == str(threshold)

    assert fdt(dtb, "/gizlet-audio", "speaker-headroom-default-db", "u") == "0"
    assert fdt(dtb, "/gizlet-audio", "speaker-headroom-stock-min-db", "u") == "0"
    assert fdt(dtb, "/gizlet-audio", "speaker-headroom-min-db", "u") == "0"
    assert fdt(dtb, "/gizlet-audio", "speaker-boost-default-db", "u") == "8"
    assert fdt(dtb, "/gizlet-audio", "speaker-boost-stock-max-db", "u") == "8"
    assert fdt(dtb, "/gizlet-audio", "speaker-boost-max-db", "u") == "12"

    panel_lines = _decode_panel_lines(dtb, fdt, panel)
    assert panel_lines[:3] == [
        "G size=52,70 delays=20,20,20,120,20 format=rgb888 lanes=4 flags=0xa03",
        "M clock=30000 horizontal=640,150,50,150 vertical=480,20,6,12 default=1",
        "M clock=30000 horizontal=640,150,40,135 vertical=480,20,6,12",
    ]
    assert _dcs_stream_sha256(panel_lines[3:]) == "34cf191188f53d3ea73387b6ba3bab605f0d0c8694dc9f7376d227de672020fe"
