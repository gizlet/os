from board_checks import GPIO0, GPIO2, GPIO3, OTG, OTG_PHY, OTG_PORT, PANEL, PMIC, TF1, UART2, Board


def check(dtb, fdt, check_device_tree):
    board = Board(dtb, fdt, check_device_tree)
    board.identity("Powkiddy RGB10MAX2", "powkiddy,rk3326-rgb10max2")
    board.console(UART2)
    board.mmc_numbers(TF1)
    board.card_slots(TF1)
    board.card_rails(always_on=False)
    board.battery(4200000)
    board.charger_detect(GPIO0, 11)
    # An internal GL850G USB hub hosts the onboard RTL8723BU Wi-Fi/BT combo and
    # the external OTG port behind usb20_otg powered by vcc_host (GPIO0_PB7).
    board.has([
        [OTG, "status", "okay"],
        [OTG, "dr_mode", "host"],
        [OTG_PHY, "status", "okay"],
        [OTG_PORT, "label", "otg"],
        [OTG_PORT, "modes", "host"],
        [OTG_PORT, "default-mode", "host"],
        [OTG_PORT, "controllers", "ff300000.usb"],
        ["/regulator-vcc-host", "regulator-name", "vcc_host"],
        ["/regulator-vcc-host", "regulator-boot-on", ""],
        ["/usb@ff340000", "status", "disabled"],
        ["/usb@ff350000", "status", "disabled"],
        ["/pwm@ff200000", "status", "disabled"],
        ["/pwm@ff200030", "status", "disabled"],
        ["/spi@ff3a0000", "status", "disabled"],
    ], [
        [OTG, "phys", OTG_PHY],
        [OTG, "vbus-supply", "/regulator-vcc-host"],
    ])
    board.absent(OTG, "usb-role-switch", "role-switch-default-mode")
    board.absent(OTG_PORT, "internal-role")
    board.absent("/regulator-vcc-host", "regulator-always-on")
    assert board.read("/rga@ff480000", "compatible", "s").split() == [
        "rockchip,px30-rga",
        "rockchip,rk3288-rga",
    ]
    # 5" 480x854 2-lane DSI ST7701S portrait panel mounted at 270 deg.
    board.panel([
        "G size=69,139 delays=2,20,10,50,10 format=rgb888 lanes=2 flags=0xa03",
        "M clock=27500 horizontal=480,2,10,2 vertical=854,12,2,60 default=1",
    ], init="d29dbc887b9e2e2eda1f375cd5a865acbd52809ddca09ad61c83a756b2d7b1e5", probe=False)
    board.has([
        [PANEL, "rotation", "270"],
        [PMIC + "/regulators/LDO_REG8", "regulator-min-microvolt", "3300000"],
        [PMIC + "/regulators/LDO_REG8", "regulator-max-microvolt", "3300000"],
    ], [
        [PANEL, "vdd-supply", PMIC + "/regulators/LDO_REG8"],
        [PANEL, "iovcc-supply", PMIC + "/regulators/LDO_REG8"],
    ])
    board.gpios((PANEL, "reset-gpios", GPIO3, 16, 1))
    # Direct RK817 speaker/headphone routing with GPIO2_PC6 jack detect.
    board.has([["/rk817-sound", "simple-audio-card,name", "rk817_int"]])
    board.gpios(("/rk817-sound", "simple-audio-card,hp-det-gpios", GPIO2, 22, 0))
    board.speaker(headroom=4)
    # 18-button rocknix-singleadc-joypad with GPIO3_PB1 ('-') FN key,
    # GPIO3_PB4 ('+') F1 key, and physical stacked shoulder trigger mapping.
    pad = "/retrogame_joypad_s2_f1"
    board.has([
        [pad, "status", "okay"],
        [pad, "compatible", "rocknix-singleadc-joypad"],
        [pad, "joypad-name", "r36s_Gamepad"],
        [pad, "joypad-vendor", "1"],
        [pad, "joypad-product", "4488"],
        [pad, "joypad-revision", "392"],
        [pad, "amux-channel-mapping", "1 0 2 3"],
        [pad, "invert-absx", ""],
        [pad, "invert-absy", ""],
        [pad, "invert-absrx", ""],
    ])
    expected_buttons = {
        "up": "544",       # BTN_DPAD_UP
        "down": "545",     # BTN_DPAD_DOWN
        "left": "546",     # BTN_DPAD_LEFT
        "right": "547",    # BTN_DPAD_RIGHT
        "a": "305",        # BTN_EAST
        "b": "304",        # BTN_SOUTH
        "x": "307",        # BTN_NORTH
        "y": "308",        # BTN_WEST
        "select": "314",   # BTN_SELECT
        "start": "315",    # BTN_START
        "thumbl": "317",   # BTN_THUMBL
        "thumbr": "318",   # BTN_THUMBR
        "tl": "310",       # BTN_TL  (L1 = GPIO3_PB2)
        "tr": "311",       # BTN_TR  (R1 = GPIO3_PB7)
        "tl2": "312",      # BTN_TL2 (L2 = GPIO2_PA6)
        "tr2": "313",      # BTN_TR2 (R2 = GPIO2_PA7)
        "mode": "316",     # BTN_MODE (FN = GPIO3_PB1)
        "f1": "704",       # BTN_TRIGGER_HAPPY1 (F1 = GPIO3_PB4)
    }
    seen_codes = set()
    for btn, code in expected_buttons.items():
        actual = board.read(f"{pad}/{btn}", "linux,code", "u")
        assert actual == code, f"{pad}/{btn}: expected {code}, got {actual}"
        assert actual not in seen_codes, f"duplicate keycode {actual} on {pad}/{btn}"
        seen_codes.add(actual)
    assert len(seen_codes) == 18
    board.gpios(
        (pad + "/tl", "gpios", GPIO3, 10, 1),
        (pad + "/tr", "gpios", GPIO3, 15, 1),
        (pad + "/tl2", "gpios", GPIO2, 6, 1),
        (pad + "/tr2", "gpios", GPIO2, 7, 1),
        (pad + "/mode", "gpios", GPIO3, 9, 1),
        (pad + "/f1", "gpios", GPIO3, 12, 1),
        ("/gpio-keys-vol/button-volume-up", "gpios", GPIO2, 0, 1),
        ("/gpio-keys-vol/button-vol-down", "gpios", GPIO2, 1, 1),
    )
    btn_pins = [int(v) for v in board.read("/pinctrl/btns/btn-pins-max2", "rockchip,pins", "u").split()]
    assert len(btn_pins) == 18 * 4, f"expected 18 btn pinctrl entries, got {len(btn_pins) // 4}"
    pin_triples = {(btn_pins[i], btn_pins[i + 1], btn_pins[i + 2]) for i in range(0, len(btn_pins), 4)}
    assert (3, 12, 0) in pin_triples, "GPIO3_PB4 missing from btn-pins-max2"
    board.has([
        ["/gpio-keys-vol", "compatible", "gpio-keys"],
        ["/gpio-keys-vol", "autorepeat", ""],
        ["/gpio-keys-vol/button-volume-up", "linux,code", "115"],
        ["/gpio-keys-vol/button-vol-down", "linux,code", "114"],
    ])
