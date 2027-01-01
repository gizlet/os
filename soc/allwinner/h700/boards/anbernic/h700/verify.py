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
    # Linux 7.1.2 sun50i-de2-bus requires sram-section@0 with sun50i-a64-sram-c compatible.
    sram_c = "/soc/syscon@3000000/sram@28000/sram-section@0"
    sram_compat = fdt(dtb, sram_c, "compatible", "s").split()
    assert "allwinner,sun50i-a64-sram-c" in sram_compat, f"missing sram-c compatible: {sram_compat}"
    assert fdt(dtb, "/soc/bus@1000000", "allwinner,sram", "x").split() == [
        fdt(dtb, sram_c, "phandle", "x"),
        "1",
    ], "DE33 bus must reference sram-section@0"
    # DCDC3 (vdd-dram) allows 1.1 V (LPDDR4) through 1.2 V (LPDDR3) so Linux preserves SPL's rail.
    dcdc3 = "/soc/i2c@7081400/pmic@34/regulators/dcdc3"
    assert fdt(dtb, dcdc3, "regulator-min-microvolt", "u") == "1100000"
    assert fdt(dtb, dcdc3, "regulator-max-microvolt", "u") == "1200000"
    # Face buttons X (north, PA2) and Y (west, PA3) match positional evdev codes.
    pio_phandle = fdt(dtb, "/soc/pinctrl@300b000", "phandle", "u")
    assert fdt(dtb, "/rocknix-singleadc-joypad/sw7", "gpios", "u").split() == [pio_phandle, "0", "2", "1"]
    assert fdt(dtb, "/rocknix-singleadc-joypad/sw7", "linux,code", "u") == "307"
    assert fdt(dtb, "/rocknix-singleadc-joypad/sw8", "gpios", "u").split() == [pio_phandle, "0", "3", "1"]
    assert fdt(dtb, "/rocknix-singleadc-joypad/sw8", "linux,code", "u") == "308"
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
    if "anbernic,rg28xx" in compatible:
        assert fdt(dtb, "/spi/panel@0", "rotation", "u") == "270"
    if any(m in compatible for m in ("anbernic,rg40xx-h", "anbernic,rg40xx-V", "anbernic,rgcubexx")):
        assert fdt(dtb, "/soc/serial@5001400", "status") == "okay"
        assert fdt(dtb, "/leds/led-rgb", "function") == "kbd_backlight"
        assert fdt(dtb, "/leds/led-rgb", "gpios", "u").split() == [pio_phandle, "8", "7", "0"]
    # Backported upstream H616 UART compatible (256 B FIFO, UART_CAP_AFE,
    # PIO-only, SKIP_SET_RATE, avoiding H616 0xb4/0xc0 probe overlap) plus
    # internal pull-ups on UART1 (RTL8821CS Bluetooth) pins.
    for uart in ("/soc/serial@5000000", "/soc/serial@5000400", "/soc/serial@5001400"):
        uart_compat = fdt(dtb, uart, "compatible", "s").split()
        assert uart_compat == ["allwinner,sun50i-h616-uart", "snps,dw-apb-uart"], (
            f"unexpected {uart} compatible: {uart_compat}"
        )
    if fdt(dtb, "/soc/serial@5000400", "status") == "okay":
        assert fdt(dtb, "/soc/pinctrl@300b000/uart1-pins", "bias-pull-up") == ""
        assert fdt(dtb, "/soc/pinctrl@300b000/uart1-rts-cts-pins", "bias-pull-up") == ""
    # Per-board /gizlet-audio declaration (RG40XX H trims default/stock-max Line Out to 28/31).
    assert fdt(dtb, "/gizlet-audio", "line-out-min", "u") == "16"
    assert fdt(dtb, "/gizlet-audio", "line-out-max", "u") == "31"
    assert fdt(dtb, "/gizlet-audio", "line-out-headphone", "u") == "31"
    assert fdt(dtb, "/gizlet-audio", "speaker-boost-default-db", "u") == "8"
    assert fdt(dtb, "/gizlet-audio", "speaker-boost-stock-max-db", "u") == "8"
    assert fdt(dtb, "/gizlet-audio", "speaker-boost-max-db", "u") == "12"
    expected_line_out = "28" if "anbernic,rg40xx-h" in compatible else "31"
    assert fdt(dtb, "/gizlet-audio", "line-out-default", "u") == expected_line_out
    assert fdt(dtb, "/gizlet-audio", "line-out-stock-max", "u") == expected_line_out
