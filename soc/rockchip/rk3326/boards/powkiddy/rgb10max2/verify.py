from board_checks import GPIO0, GPIO2, GPIO3, PANEL, PMIC, TF1, UART2, Board


def check(dtb, fdt, check_device_tree):
    board = Board(dtb, fdt, check_device_tree)
    board.identity("Powkiddy RGB10MAX2", "powkiddy,rk3326-rgb10max2")
    board.console(UART2)
    board.mmc_numbers(TF1)
    board.card_slots(TF1)
    board.card_rails(always_on=False)
    board.battery(4200000)
    board.charger_detect(GPIO0, 11)
    board.otg_port(vbus="/regulator-vcc-host")
    board.has([
        ["/pwm@ff200000", "status", "disabled"],
        ["/pwm@ff200030", "status", "disabled"],
        ["/spi@ff3a0000", "status", "disabled"],
    ])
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
    # 17-button rocknix-singleadc-joypad with GPIO3_PB1 ('-') FN key.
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
        [pad + "/mode", "linux,code", "316"],
    ])
    board.gpios(
        (pad + "/mode", "gpios", GPIO3, 9, 1),
        ("/gpio-keys-vol/button-volume-up", "gpios", GPIO2, 0, 1),
        ("/gpio-keys-vol/button-vol-down", "gpios", GPIO2, 1, 1),
    )
    board.has([
        ["/gpio-keys-vol", "compatible", "gpio-keys"],
        ["/gpio-keys-vol", "autorepeat", ""],
        ["/gpio-keys-vol/button-volume-up", "linux,code", "115"],
        ["/gpio-keys-vol/button-vol-down", "linux,code", "114"],
    ])
