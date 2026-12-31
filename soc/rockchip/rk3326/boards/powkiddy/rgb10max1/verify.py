from board_checks import GPIO0, GPIO2, GPIO3, PANEL, PMIC, TF1, UART2, Board


def check(dtb, fdt, check_device_tree):
    board = Board(dtb, fdt, check_device_tree)
    board.identity("Powkiddy RGB10 Max 1", "powkiddy,rgb10max1")
    board.console(UART2)
    board.mmc_numbers(TF1)
    board.card_slots(TF1)
    board.card_rails(always_on=False)
    board.battery(4200000)
    board.charger_detect(GPIO0, 11)
    board.otg_port(vbus="/regulator-vcc-host")
    board.has([
        ["/pwm@ff200000", "status", "disabled"],
        ["/spi@ff3a0000", "status", "disabled"],
    ])
    assert board.read("/rga@ff480000", "compatible", "s").split() == [
        "rockchip,px30-rga",
        "rockchip,rk3288-rga",
    ]
    # 5" 480x854 ST7701 portrait panel mounted at 270 deg (left side up).
    assert board.read(PANEL, "compatible", "s").split() == [
        "elida,kd50t048a",
        "sitronix,st7701",
    ]
    board.has([[PANEL, "rotation", "270"]], [
        [PANEL, "VCC-supply", PMIC + "/regulators/LDO_REG8"],
        [PANEL, "IOVCC-supply", PMIC + "/regulators/LDO_REG8"],
    ])
    board.gpios((PANEL, "reset-gpios", GPIO3, 16, 0))
    # Direct RK817 speaker/headphone routing with GPIO2_PC6 jack detect.
    board.has([["/rk817-sound", "simple-audio-card,name", "rk817_int"]])
    board.gpios(("/rk817-sound", "simple-audio-card,hp-det-gpios", GPIO2, 22, 0))
    board.speaker(headroom=2)
    # 17-button rocknix-singleadc-joypad with dedicated GPIO2_PA1 FN key.
    pad = "/retrogame_joypad_s2_f1"
    board.has([
        [pad, "status", "okay"],
        [pad, "compatible", "rocknix-singleadc-joypad"],
        [pad, "joypad-name", "r36s_Gamepad"],
        [pad, "joypad-vendor", "1"],
        [pad, "joypad-product", "4488"],
        [pad, "joypad-revision", "392"],
        [pad, "amux-channel-mapping", "0 1 2 3"],
        [pad + "/mode", "linux,code", "316"],
    ])
    board.gpios(
        (pad + "/mode", "gpios", GPIO2, 1, 1),
        ("/gpio-keys-vol/button-vol-down", "gpios", GPIO3, 9, 1),
        ("/gpio-keys-vol/button-volume-up", "gpios", GPIO3, 12, 1),
    )
    board.has([
        ["/gpio-keys-vol", "compatible", "gpio-keys"],
        ["/gpio-keys-vol", "autorepeat", ""],
        ["/gpio-keys-vol/button-vol-down", "linux,code", "114"],
        ["/gpio-keys-vol/button-volume-up", "linux,code", "115"],
    ])
