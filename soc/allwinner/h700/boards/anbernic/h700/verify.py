import subprocess


def _has_prop(dtb, fdt, node, prop):
    try:
        fdt(dtb, node, prop)
    except subprocess.CalledProcessError:
        return False
    return True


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
    # Cedrus V4L2 video engine and shared DE33 IOMMU master 0 (planes@100000).
    ve_sram = "/soc/syscon@3000000/sram@1a00000/sram-section@0"
    assert fdt(dtb, ve_sram, "compatible", "s").split() == ["allwinner,sun50i-h616-ve-sram"]
    iommu_phandle = fdt(dtb, "/soc/iommu@30f0000", "phandle", "u")
    assert fdt(dtb, "/soc/bus@1000000/planes@100000", "iommus", "u").split() == [
        iommu_phandle,
        "0",
    ], "DE33 planes must attach to IOMMU master 0"
    ve_node = "/soc/video-codec@1c0e000"
    assert fdt(dtb, ve_node, "compatible", "s").split() == ["allwinner,sun50i-h616-video-engine"]
    assert fdt(dtb, ve_node, "interrupts", "u").split() == ["0", "93", "4"]
    assert fdt(dtb, ve_node, "clock-names", "s").split() == ["ahb", "mod", "ram"]
    assert fdt(dtb, ve_node, "iommus", "u").split() == [iommu_phandle, "3", iommu_phandle, "2"]
    assert fdt(dtb, ve_node, "allwinner,sram", "x").split() == [
        fdt(dtb, ve_sram, "phandle", "x"),
        "1",
        fdt(dtb, sram_c, "phandle", "x"),
        "1",
    ]
    # DCDC3 (vdd-dram) allows 1.1 V (LPDDR4) through 1.2 V (LPDDR3) so Linux preserves SPL's rail.
    dcdc3 = "/soc/i2c@7081400/pmic@34/regulators/dcdc3"
    assert fdt(dtb, dcdc3, "regulator-min-microvolt", "u") == "1100000"
    assert fdt(dtb, dcdc3, "regulator-max-microvolt", "u") == "1200000"
    # Face buttons A (east, PA0), B (south, PA1), X (north, PA2), and Y (west, PA3)
    # match positional evdev codes across all H700 boards.
    pio_phandle = fdt(dtb, "/soc/pinctrl@300b000", "phandle", "u")
    assert fdt(dtb, "/rocknix-singleadc-joypad/sw5", "gpios", "u").split() == [pio_phandle, "0", "0", "1"]
    assert fdt(dtb, "/rocknix-singleadc-joypad/sw5", "linux,code", "u") == "305"
    assert fdt(dtb, "/rocknix-singleadc-joypad/sw6", "gpios", "u").split() == [pio_phandle, "0", "1", "1"]
    assert fdt(dtb, "/rocknix-singleadc-joypad/sw6", "linux,code", "u") == "304"
    assert fdt(dtb, "/rocknix-singleadc-joypad/sw7", "gpios", "u").split() == [pio_phandle, "0", "2", "1"]
    assert fdt(dtb, "/rocknix-singleadc-joypad/sw7", "linux,code", "u") == "307"
    assert fdt(dtb, "/rocknix-singleadc-joypad/sw8", "gpios", "u").split() == [pio_phandle, "0", "3", "1"]
    assert fdt(dtb, "/rocknix-singleadc-joypad/sw8", "linux,code", "u") == "308"
    # Analog stick mux channel mapping and per-board polarity regression checks.
    assert fdt(dtb, "/rocknix-singleadc-joypad", "amux-channel-mapping", "u").split() == ["0", "2", "1", "3"]
    assert _has_prop(dtb, fdt, "/rocknix-singleadc-joypad", "invert-absx"), "missing invert-absx"
    assert _has_prop(dtb, fdt, "/rocknix-singleadc-joypad", "invert-absy"), "missing invert-absy"
    stick_boards = (
        "anbernic,rg35xx-h",
        "anbernic,rg35xx-pro",
        "anbernic,rg40xx-h",
        "anbernic,rg40xx-V",
        "anbernic,rgcubexx",
        "anbernic,rg34xx-sp",
    )
    want_amux = "4" if any(m in compatible for m in stick_boards) else "0"
    assert fdt(dtb, "/rocknix-singleadc-joypad", "amux-count", "u") == want_amux, (
        f"unexpected amux-count for {compatible}"
    )
    invert_right_boards = ("anbernic,rg40xx-h", "anbernic,rgcubexx", "anbernic,rg34xx-sp")
    want_invert_right = any(m in compatible for m in invert_right_boards)
    for prop in ("invert-absrx", "invert-absry"):
        got = _has_prop(dtb, fdt, "/rocknix-singleadc-joypad", prop)
        assert got == want_invert_right, f"{prop} expected {want_invert_right} for {compatible}, got {got}"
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
    # Legacy /leds/led-rgb gpio-leds kbd_backlight node must never exist; RGB boards
    # bind the CH32V003 MCU as a UART5 serdev multicolor LED device instead.
    assert not _has_prop(dtb, fdt, "/leds/led-rgb", "gpios"), "legacy /leds/led-rgb must be removed"
    rgb_dual_boards = ("anbernic,rg40xx-h", "anbernic,rgcubexx")
    rgb_single_boards = ("anbernic,rg40xx-V",)
    if any(m in compatible for m in rgb_dual_boards + rgb_single_boards):
        assert fdt(dtb, "/soc/serial@5001400", "status") == "okay"
        rgb_node = "/soc/serial@5001400/rgb-leds"
        assert fdt(dtb, rgb_node, "compatible", "s") == "anbernic,h700-rgb-leds"
        assert fdt(dtb, rgb_node, "enable-gpios", "u").split() == [pio_phandle, "8", "7", "0"]
        if any(m in compatible for m in rgb_dual_boards):
            assert fdt(dtb, f"{rgb_node}/multi-led@0", "reg", "u").split() == ["0", "8"]
            assert fdt(dtb, f"{rgb_node}/multi-led@0", "color", "u") == "9"
            assert fdt(dtb, f"{rgb_node}/multi-led@0", "function") == "gamepad-right"
            assert fdt(dtb, f"{rgb_node}/multi-led@8", "reg", "u").split() == ["8", "8"]
            assert fdt(dtb, f"{rgb_node}/multi-led@8", "color", "u") == "9"
            assert fdt(dtb, f"{rgb_node}/multi-led@8", "function") == "gamepad-left"
        else:
            assert fdt(dtb, f"{rgb_node}/multi-led@0", "reg", "u").split() == ["0", "16"]
            assert fdt(dtb, f"{rgb_node}/multi-led@0", "color", "u") == "9"
            assert fdt(dtb, f"{rgb_node}/multi-led@0", "function") == "gamepad"
            assert not _has_prop(dtb, fdt, f"{rgb_node}/multi-led@8", "reg"), (
                "RG40XX V must expose only a single multi-led@0 zone"
            )
    else:
        assert not _has_prop(dtb, fdt, "/soc/serial@5001400/rgb-leds", "compatible"), (
            f"non-RGB board {compatible} must not declare /soc/serial@5001400/rgb-leds"
        )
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
    # Shared H700 /gizlet-audio calibration (clean 28/31 speaker default, 31/31 headphones).
    assert fdt(dtb, "/gizlet-audio", "line-out-min", "u") == "16"
    assert fdt(dtb, "/gizlet-audio", "line-out-default", "u") == "28"
    assert fdt(dtb, "/gizlet-audio", "line-out-stock-max", "u") == "28"
    assert fdt(dtb, "/gizlet-audio", "line-out-max", "u") == "31"
    assert fdt(dtb, "/gizlet-audio", "line-out-headphone", "u") == "31"
    assert fdt(dtb, "/gizlet-audio", "speaker-boost-default-db", "u") == "4"
    assert fdt(dtb, "/gizlet-audio", "speaker-boost-stock-max-db", "u") == "6"
    assert fdt(dtb, "/gizlet-audio", "speaker-boost-max-db", "u") == "12"
