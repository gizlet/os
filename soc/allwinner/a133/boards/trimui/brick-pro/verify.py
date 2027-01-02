from device_tree import DeviceTree, init_sha256


def check(dtb, fdt, check_device_tree):
    tree = DeviceTree(dtb, fdt, check_device_tree)
    compatible = fdt(dtb, "/", "compatible", "s").split()
    assert "trimui,brick-pro" in compatible, f"unexpected compatible: {compatible}"
    assert "allwinner,sun50i-a133" in compatible, f"unexpected compatible: {compatible}"
    assert fdt(dtb, "/", "model") == "TRIMUI Brick Pro"
    gpu_compat = fdt(dtb, "/soc/gpu@1800000", "compatible", "s").split()
    assert "img,img-rogue" in gpu_compat, f"unexpected gpu compatible: {gpu_compat}"
    assert fdt(dtb, "/soc/gpu@1800000", "assigned-clock-rates", "u") == "696000000"
    de_compat = fdt(dtb, "/display-engine", "compatible", "s").split()
    assert "allwinner,sun50i-a100-display-engine" in de_compat, f"unexpected de compatible: {de_compat}"
    dsi_compat = fdt(dtb, "/soc/dsi@6504000", "compatible", "s").split()
    assert "allwinner,sun50i-a100-mipi-dsi" in dsi_compat, f"unexpected dsi compatible: {dsi_compat}"
    dphy_compat = fdt(dtb, "/soc/phy@6505000", "compatible", "s").split()
    assert "allwinner,sun50i-a100-mipi-dphy" in dphy_compat, f"unexpected dphy compatible: {dphy_compat}"
    panel = "/soc/dsi@6504000/panel@0"
    assert fdt(dtb, panel, "compatible") == "rocknix,generic-dsi"
    assert fdt(dtb, panel, "gizlet,full-panel-init") == ""
    lines = tree.lines(panel, "panel_description")
    assert lines == [
        "G size=81,61 delays=20,120,120,20,20 format=rgb888 lanes=4 flags=0xa05",
        "M clock=57000 horizontal=1024,120,10,30 vertical=768,21,4,7 default=1",
    ], lines

    # Multi-panel MIPI DSI variants probed at runtime via DCS 0xda/0xdb/0xdc.
    expected_variants = {
        "panel-gh7003": (
            ["112", "3", "10"],
            165,
            "f0546a8cf3c6d2b76b3dffd74783004297d23f840536b086dd6d85d528db5cac",
        ),
        "panel-otm1289a": (
            ["97", "0", "256"],
            70,
            "099e956e6dca9c06b48e1c9c75d616e7da901282f5ca0991d8232206903c2834",
        ),
        "panel-er68576": (
            ["232", "133", "118"],
            27,
            "d94d87c807e2e4898cb35399dcaa1f8d51aa7d3687002ac8608465db243f8244",
        ),
        "panel-st7703": (
            ["56", "33", "31"],
            23,
            "e9e8357796ffc47c2b27755ba234fd717fe9108937028a2d206f7adb8849de05",
        ),
        "panel-nv3052": (
            ["48", "82", "3"],
            141,
            "e363cb39b59ef246f6c3a10a2cf26af2f93729db32fc570fe989e6f138e31f79",
        ),
        "panel-jd9168": (
            ["145", "104", "3"],
            29,
            "60ffdd8b491dc00a8d05316a58f9f05c13dffd75082aab96b3671f49fc7ff51b",
        ),
    }
    for vname, (match_id, count, sha) in expected_variants.items():
        vnode = f"{panel}/{vname}"
        assert fdt(dtb, vnode, "gizlet,match-id", "u").split() == match_id, vname
        vlines = tree.lines(vnode, "panel_description")
        assert len(vlines) == count, f"{vname}: unexpected DCS init length {len(vlines)}"
        assert init_sha256(vlines) == sha, vname
    pwms = fdt(dtb, "/backlight", "pwms", "u").split()
    assert pwms[0] == fdt(dtb, "/soc/pwm@300a000", "phandle", "u"), pwms
    assert pwms[1:] == ["0", "20000", "0"], pwms
    levels = [int(v) for v in fdt(dtb, "/backlight", "brightness-levels", "u").split()]
    assert levels == list(range(256)), f"unexpected backlight levels count={len(levels)}"
    assert fdt(dtb, "/backlight", "default-brightness-level", "u") == "160"

    # Built-in gamepad and volume controls (TG4040 s_key_io pinout).
    expected_gamepad_codes = {
        "button-a": "305",          # BTN_EAST
        "button-b": "304",          # BTN_SOUTH
        "button-x": "307",          # BTN_NORTH
        "button-y": "308",          # BTN_WEST
        "button-dpad-up": "544",    # BTN_DPAD_UP
        "button-dpad-down": "545",  # BTN_DPAD_DOWN
        "button-dpad-left": "546",  # BTN_DPAD_LEFT
        "button-dpad-right": "547", # BTN_DPAD_RIGHT
        "button-l1": "310",         # BTN_TL
        "button-r1": "311",         # BTN_TR
        "button-l2": "312",         # BTN_TL2
        "button-r2": "313",         # BTN_TR2
        "button-thumbl": "317",     # BTN_THUMBL
        "button-thumbr": "318",     # BTN_THUMBR
        "button-select": "314",     # BTN_SELECT
        "button-start": "315",      # BTN_START
        "button-menu": "316",       # BTN_MODE
        "button-home": "172",       # KEY_HOMEPAGE
        "button-f1": "704",         # BTN_TRIGGER_HAPPY1
        "button-f2": "705",         # BTN_TRIGGER_HAPPY2
    }
    for button, code in expected_gamepad_codes.items():
        assert fdt(dtb, f"/trimui-joypad/{button}", "linux,code", "u") == code, button
        flags = int(fdt(dtb, f"/trimui-joypad/{button}", "gpios", "u").split()[3])
        assert flags == 17, f"{button}: expected GPIO_ACTIVE_LOW|GPIO_PULL_UP (17), got {flags}"
    assert fdt(dtb, "/trimui-joypad", "poll-interval", "u") == "16"
    assert fdt(dtb, "/trimui-joypad", "trimui,stick-reg", "u") == "176"
    assert fdt(dtb, "/soc/i2c@5002c00/joystick@29", "reg", "u") == "41"
    assert fdt(dtb, "/soc/i2c@5002c00/joystick@28", "reg", "u") == "40"
    assert fdt(dtb, "/gpio-keys-vol/button-vol-up", "linux,code", "u") == "115"
    assert fdt(dtb, "/gpio-keys-vol/button-vol-down", "linux,code", "u") == "114"
    assert fdt(dtb, "/gpio-keys-fn/switch-fn", "linux,code", "u") == "10"

    # 23 addressable WS2812 RGB LEDs on LEDC (PE5).
    ledc_node = "/soc/led-controller@5018000"
    assert fdt(dtb, ledc_node, "status") == "okay"
    for idx in range(23):
        led_node = f"{ledc_node}/multi-led@{idx:x}"
        assert fdt(dtb, led_node, "reg", "u") == str(idx), led_node
        assert fdt(dtb, led_node, "function") == "gamepad", led_node
        assert fdt(dtb, led_node, "function-enumerator", "u") == str(idx), led_node

    # Onboard A100 audio codec (DMA DRQ 7, HMIC IRQ SPI 25, PH6 speaker PA, HPOUT shared routing).
    codec_node = "/soc/codec@5096000"
    assert fdt(dtb, codec_node, "clock-names", "s").split() == ["apb", "codec"]
    assert fdt(dtb, codec_node, "dma-names") == "tx"
    assert fdt(dtb, codec_node, "interrupts", "u").split() == ["0", "25", "4"]
    dmas = fdt(dtb, codec_node, "dmas", "u").split()
    assert dmas == [fdt(dtb, "/soc/dma-controller@3002000", "phandle", "u"), "7"], dmas
    pa_gpios = fdt(dtb, codec_node, "allwinner,pa-gpios", "u").split()
    assert pa_gpios == [fdt(dtb, "/soc/pinctrl@300b000", "phandle", "u"), "7", "6", "0"], pa_gpios
    routing = fdt(dtb, codec_node, "allwinner,audio-routing", "s").split()
    assert routing == ["Speaker", "HPOUT", "Headphone", "HPOUT"], routing

    # PMIC (AXP2202 / AXP717) on r_i2c0 with NMI wakeup IRQ and real power rails.
    pmic_node = "/soc/i2c@7081400/pmic@34"
    assert fdt(dtb, pmic_node, "reg", "u") == "52"
    assert fdt(dtb, pmic_node, "wakeup-source") == ""
    assert fdt(dtb, pmic_node, "interrupts", "u").split() == ["0", "8"]
    assert fdt(dtb, f"{pmic_node}/regulators/cldo4", "regulator-name") == "vcc-lcd"
    assert fdt(dtb, f"{pmic_node}/regulators/cldo1", "regulator-name") == "vcc-1v8"
    assert fdt(dtb, f"{pmic_node}/regulators/cldo3", "regulator-name") == "vcc-3v3"
    assert fdt(dtb, f"{pmic_node}/regulators/bldo1", "regulator-name") == "vcc-wifi"
    assert fdt(dtb, "/soc/mmc@4022000", "max-frequency", "u") == "50000000"

    # Onboard XR829 Bluetooth over UART1 + rfkill-gpio on PL2 (BT_RST_N).
    uart1_compat = fdt(dtb, "/soc/serial@5000400", "compatible", "s").split()
    assert uart1_compat == ["allwinner,sun50i-a100-uart", "snps,dw-apb-uart"], uart1_compat
    assert fdt(dtb, "/aliases", "serial1") == "/soc/serial@5000400"
    bt_rst = fdt(dtb, "/rfkill-bt", "shutdown-gpios", "u").split()
    assert bt_rst == [fdt(dtb, "/soc/pinctrl@7022000", "phandle", "u"), "0", "2", "0"], bt_rst

    check_device_tree(dtb, {
        "properties": [
            ["/soc/mmc@4020000", "status", "okay"],
            ["/soc/mmc@4021000", "status", "okay"],
            ["/soc/mmc@4022000", "status", "okay"],
            ["/soc/serial@5000000", "status", "okay"],
            ["/soc/serial@5000400", "status", "okay"],
            ["/rfkill-bt", "compatible", "rfkill-gpio"],
            ["/rfkill-bt", "label", "rfkill-xr829-bt"],
            ["/rfkill-bt", "radio-type", "bluetooth"],
            ["/soc/i2c@5002c00", "status", "okay"],
            ["/soc/i2c@7081400", "status", "okay"],
            ["/soc/i2c@7081400/pmic@34", "compatible", "x-powers,axp717"],
            ["/soc/i2c@7081400/pmic@34/adc", "compatible", "x-powers,axp717-adc"],
            ["/soc/i2c@7081400/pmic@34/battery-power", "compatible", "x-powers,axp717-battery-power-supply"],
            ["/soc/i2c@7081400/pmic@34/usb-power", "compatible", "x-powers,axp717-usb-power-supply"],
            ["/battery", "compatible", "simple-battery"],
            ["/soc/i2c@5002c00/joystick@29", "compatible", "trimui,i2c-joystick"],
            ["/soc/i2c@5002c00/joystick@28", "compatible", "trimui,i2c-joystick"],
            ["/soc/codec@5096000", "compatible", "allwinner,sun50i-a100-codec"],
            ["/soc/codec@5096000", "status", "okay"],
            ["/soc/usb@5100000", "status", "okay"],
            ["/soc/usb@5100000", "dr_mode", "otg"],
            ["/soc/usb@5100000", "usb-role-switch", ""],
            ["/soc/usb@5100000", "role-switch-default-mode", "peripheral"],
            ["/gizlet-usb-ports/port-bottom", "label", "bottom"],
            ["/gizlet-usb-ports/port-bottom", "default-mode", "disabled"],
            ["/gizlet-usb-ports/port-top", "label", "top"],
            ["/gizlet-usb-ports/port-top", "default-mode", "host"],
            ["/soc/gpu@1800000", "status", "okay"],
            ["/soc/pwm@300a000", "compatible", "allwinner,sun50i-a100-pwm"],
            ["/soc/pwm@300a000", "status", "okay"],
            ["/soc/dsi@6504000", "status", "okay"],
            ["/backlight", "compatible", "pwm-backlight"],
            ["/soc/tcon-top@6510000", "compatible", "allwinner,sun50i-a100-tcon-top"],
            ["/trimui-joypad", "compatible", "trimui,brick-pro-joypad"],
            ["/trimui-joypad", "label", "TRIMUI Brick Pro Gamepad"],
            ["/gpio-keys-vol", "compatible", "gpio-keys"],
            ["/gpio-keys-vol", "label", "gpio-keys-vol"],
            ["/gpio-keys-fn", "compatible", "gpio-keys"],
            ["/vibrator", "compatible", "gpio-vibrator"],
        ],
        "links": [
            ["/display-engine", "allwinner,pipelines", "/soc/bus@6000000/mixer@100000"],
            ["/soc/bus@6000000/mixer@100000/ports/port@1/endpoint", "remote-endpoint", "/soc/tcon-top@6510000/ports/port@0/endpoint"],
            ["/soc/tcon-top@6510000/ports/port@0/endpoint", "remote-endpoint", "/soc/bus@6000000/mixer@100000/ports/port@1/endpoint"],
            ["/soc/tcon-top@6510000/ports/port@1/endpoint@0", "remote-endpoint", "/soc/lcd-controller@6511000/ports/port@0/endpoint@0"],
            ["/soc/lcd-controller@6511000/ports/port@0/endpoint@0", "remote-endpoint", "/soc/tcon-top@6510000/ports/port@1/endpoint@0"],
            ["/soc/lcd-controller@6511000/ports/port@1/endpoint@1", "remote-endpoint", "/soc/dsi@6504000/port/endpoint"],
            ["/soc/dsi@6504000/port/endpoint", "remote-endpoint", "/soc/lcd-controller@6511000/ports/port@1/endpoint@1"],
            ["/soc/dsi@6504000", "phys", "/soc/phy@6505000"],
            ["/soc/dsi@6504000", "pinctrl-0", "/soc/pinctrl@300b000/dsi-4lane-pins"],
            ["/soc/pwm@300a000", "pinctrl-0", "/soc/pinctrl@300b000/pwm0-pd23-pin"],
            ["/soc/i2c@5002c00", "pinctrl-0", "/soc/pinctrl@300b000/i2c3-pe-pins"],
            ["/soc/serial@5000400", "pinctrl-0", "/soc/pinctrl@300b000/uart1-pg-pins"],
            ["/soc/dsi@6504000", "vcc-dsi-supply", "/soc/i2c@7081400/pmic@34/regulators/cldo1"],
            ["/soc/dsi@6504000/panel@0", "vdd-supply", "/soc/i2c@7081400/pmic@34/regulators/cldo4"],
            ["/soc/dsi@6504000/panel@0", "iovcc-supply", "/soc/i2c@7081400/pmic@34/regulators/cldo1"],
            ["/soc/dsi@6504000/panel@0", "backlight", "/backlight"],
            ["/soc/mmc@4020000", "vmmc-supply", "/soc/i2c@7081400/pmic@34/regulators/cldo3"],
            ["/soc/mmc@4021000", "vmmc-supply", "/soc/i2c@7081400/pmic@34/regulators/bldo1"],
            ["/soc/mmc@4022000", "vmmc-supply", "/soc/i2c@7081400/pmic@34/regulators/cldo3"],
            ["/soc/mmc@4022000", "vqmmc-supply", "/soc/i2c@7081400/pmic@34/regulators/cldo1"],
            ["/trimui-joypad", "trimui,left-stick", "/soc/i2c@5002c00/joystick@29"],
            ["/trimui-joypad", "trimui,right-stick", "/soc/i2c@5002c00/joystick@28"],
            ["/soc/led-controller@5018000", "pinctrl-0", "/soc/pinctrl@300b000/ledc-pe-pin"],
            ["/soc/i2c@7081400/pmic@34", "interrupt-parent", "/soc/interrupt-controller@7010320"],
            ["/soc/i2c@7081400/pmic@34/battery-power", "monitored-battery", "/battery"],
            ["/soc/phy@5100400", "usb0_vbus_power-supply", "/soc/i2c@7081400/pmic@34/usb-power"],
        ],
    })
    assert fdt(dtb, "/gizlet-usb-ports/port-bottom", "modes", "s").split() == [
        "disabled",
        "host",
        "device",
    ]
    assert fdt(dtb, "/gizlet-usb-ports/port-bottom", "controllers", "s").split() == [
        "5100000.usb",
        "5101000.usb",
        "5101400.usb",
    ]
    assert fdt(dtb, "/gizlet-usb-ports/port-top", "modes", "s").split() == [
        "host",
    ]
    assert fdt(dtb, "/gizlet-usb-ports/port-top", "controllers", "s").split() == [
        "5200000.usb",
        "5200400.usb",
    ]
    tree.absent("/gizlet-audio", "line-out-min", "line-out-default", "line-out-stock-max", "line-out-max")
    assert fdt(dtb, "/gizlet-audio", "headphone-default", "u") == "7"
    assert fdt(dtb, "/gizlet-audio", "speaker-boost-default-db", "u") == "4"
    assert fdt(dtb, "/gizlet-audio", "speaker-boost-stock-max-db", "u") == "6"
    assert fdt(dtb, "/gizlet-audio", "speaker-boost-max-db", "u") == "12"

    # A100/A133 IOMMU (no reset line), DE2 mixer0 master 0, and Cedrus V4L2 video engine.
    de2_sram = "/soc/syscon@3000000/sram@24000/sram-section@0"
    assert fdt(dtb, de2_sram, "compatible", "s").split() == [
        "allwinner,sun50i-a100-sram-c",
        "allwinner,sun50i-a64-sram-c",
    ]
    ve_sram = "/soc/syscon@3000000/sram@1a00000/sram-section@0"
    assert fdt(dtb, ve_sram, "compatible", "s").split() == [
        "allwinner,sun50i-a100-ve-sram",
        "allwinner,sun50i-h616-ve-sram",
    ]
    iommu_node = "/soc/iommu@30f0000"
    assert fdt(dtb, iommu_node, "compatible", "s").split() == ["allwinner,sun50i-a100-iommu"]
    assert fdt(dtb, iommu_node, "interrupts", "u").split() == ["0", "66", "4"]
    tree.absent(iommu_node, "resets")
    iommu_phandle = fdt(dtb, iommu_node, "phandle", "u")
    assert fdt(dtb, "/soc/bus@6000000/mixer@100000", "iommus", "u").split() == [
        iommu_phandle,
        "0",
    ], "DE2 mixer0 must attach to IOMMU master 0"
    ve_node = "/soc/video-codec@1c0e000"
    assert fdt(dtb, ve_node, "compatible", "s").split() == ["allwinner,sun50i-a100-video-engine"]
    assert fdt(dtb, ve_node, "interrupts", "u").split() == ["0", "94", "4"]
    assert fdt(dtb, ve_node, "clock-names", "s").split() == ["ahb", "mod", "ram"]
    assert fdt(dtb, ve_node, "iommus", "u").split() == [iommu_phandle, "2"]
    assert fdt(dtb, ve_node, "allwinner,sram", "x").split() == [
        fdt(dtb, ve_sram, "phandle", "x"),
        "1",
    ]
