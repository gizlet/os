def check(dtb, fdt, check_device_tree):
    compatible = fdt(dtb, "/", "compatible", "s").split()
    assert "allwinner,sun50i-h700" in compatible, f"unexpected compatible: {compatible}"
    model = fdt(dtb, "/", "model")
    assert model.startswith("Anbernic RG"), f"unexpected model: {model}"
    check_device_tree(dtb, {
        "properties": [
            ["/soc/mmc@4020000", "status", "okay"],
            ["/soc/serial@5000000", "status", "okay"],
            ["/soc/gpu@1800000", "status", "okay"],
            ["/soc/usb@5100000", "status", "okay"],
            ["/soc/usb@5100000", "dr_mode", "otg"],
            ["/soc/usb@5100000", "usb-role-switch", ""],
            ["/soc/usb@5100000", "role-switch-default-mode", "peripheral"],
            ["/gizlet-usb-ports/port-otg", "label", "otg"],
            ["/gizlet-usb-ports/port-otg", "default-mode", "disabled"],
        ],
    })
    assert fdt(dtb, "/gizlet-usb-ports/port-otg", "modes", "s").split() == [
        "disabled",
        "host",
        "device",
    ]
    assert fdt(dtb, "/gizlet-usb-ports/port-otg", "controllers", "s").split() == [
        "5100000.usb",
        "5101000.usb",
        "5101400.usb",
    ]
    if "anbernic,rg35xx-h" in compatible:
        assert fdt(dtb, "/gizlet-usb-ports/port-host", "label") == "host"
        assert fdt(dtb, "/gizlet-usb-ports/port-host", "modes", "s").split() == ["host"]
        assert fdt(dtb, "/gizlet-usb-ports/port-host", "default-mode") == "host"
        assert fdt(dtb, "/gizlet-usb-ports/port-host", "controllers", "s").split() == [
            "5200000.usb",
            "5200400.usb",
        ]
