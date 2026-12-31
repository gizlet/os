from board_checks import GPIO0, PMIC, TF1, TF2, UART2, Board


def check(dtb, fdt, check_device_tree):
    board = Board(dtb, fdt, check_device_tree)
    board.identity("Powkiddy RGB20S", "powkiddy,rgb20s")
    board.console(UART2)
    board.mmc_numbers(TF2, TF1)
    board.card_slots(TF1, TF2)
    board.card_rails(always_on=True)
    board.has([[TF2, "disable-wp", ""]])
    board.battery(3500000)
    board.charger_detect(GPIO0, 11)
    board.has([[PMIC + "/charger", "rockchip,resistor-sense-micro-ohms", "0"]])
    board.otg_port(vbus=PMIC + "/regulators/OTG_SWITCH")
    board.panel([
        "G size=52,70 delays=2,1,20,120,20 format=rgb888 lanes=4 flags=0xe03",
        "M clock=26400 horizontal=640,119,2,119 vertical=480,13,2,5 default=1",
    ], init="cbe5698d25e42d93e2bed2f112db2394322252752947b0d5fa53f7fbb963b4cd", probe=True)
    board.panel_profile("st7703", "38 21 1f 83 12 f1", [
        "G size=52,70 delays=20,96,20,120,20 format=rgb888 lanes=4 flags=0xa03",
        "M clock=50000 horizontal=640,450,70,450 vertical=480,17,5,13 default=1",
    ], init="c0b3d8d711c85d52b43925a1f532f13f56a08b6ce0800b291d263f0aa37af791")
    board.has([["/rk817-sound", "simple-audio-card,name", "rk817_int"]])
    board.speaker(headroom=4)
    board.has([
        ["/joypad", "compatible", "rocknix-singleadc-joypad"],
        ["/joypad", "joypad-name", "r36s_Gamepad"],
        ["/joypad", "invert-absx", ""],
        ["/joypad", "invert-absy", ""],
        ["/joypad/sw13", "linux,code", "316"],
        ["/pwm@ff200000", "status", "okay"],
    ])
