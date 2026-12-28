"""Validate the DC35V tree extracted from the RK3326 card."""

import hashlib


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
            [tf, "no-1-8-v", ""],
            [radio, "non-removable", ""],
            [radio, "rockchip,rk915-sdio", ""],
            [radio, "no-sd", ""],
            [radio, "no-mmc", ""],
            [radio + "/wifi@1", "interrupt-names", "host-wake"],
            [emmc, "non-removable", ""],
            [emmc, "no-sdio", ""],
            [emmc, "no-sd", ""],
            [panel, "compatible", "rocknix,generic-dsi"],
            [panel, "gizlet,full-panel-init", ""],
            [pad, "joypad-name", "r36s_Gamepad"],
            ["/rk817-sound", "simple-audio-card,name", "DC35V"],
            ["/rk817-sound", "simple-audio-card,pin-switches", "Internal Speakers"],
            ["/gizlet-usb-ports/port-otg", "default-mode", "disabled"],
            ["/usb@ff300000", "dr_mode", "otg"],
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
    for node in (tf, radio, emmc, pad, "/dsi@ff450000"):
        assert fdt(dtb, node, "status") == "okay", node
    assert fdt(dtb, tf, "max-frequency", "u") == "50000000"
    assert fdt(dtb, radio, "bus-width", "u") == "4"
    assert fdt(dtb, emmc, "bus-width", "u") == "8"
    assert fdt(dtb, pad, "amux-channel-mapping", "u") == "3 2 0 1"
    assert fdt(dtb, pad + "/sw11", "linux,code", "u") == "316"
    for node, prop, address, pin in (
        (panel, "reset-gpios", "ff270000", 27),
        ("/sdio-pwrseq", "reset-gpios", "ff040000", 2),
    ):
        gpio = fdt(dtb, f"/pinctrl/gpio@{address}", "phandle", "u")
        assert fdt(dtb, node, prop, "u") == f"{gpio} {pin} 1"
    # Hash the entire NUL-delimited property including modes, DCS data and waits.
    raw = bytes(int(x, 16) for x in fdt(dtb, panel, "panel_description", "bx").split())
    assert hashlib.sha256(raw).hexdigest() == "8b719fea63079b6e6331b32621f3f1f20d0f5e653b89c36ce56b95e6e12fe7e9"
