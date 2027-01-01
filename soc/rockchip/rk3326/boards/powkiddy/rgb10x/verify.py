from board_checks import GPIO0, PANEL, PMIC, TF1, TF2, UART2, Board


def check(dtb, fdt, check_device_tree):
    board = Board(dtb, fdt, check_device_tree)
    board.identity("Powkiddy RGB10X", "powkiddy,rk3326-rgb10x")
    board.console(UART2)
    board.mmc_numbers(TF1, TF2)
    board.card_slots(TF1, TF2)
    board.card_rails(always_on=True)
    board.has([[TF2, "disable-wp", ""]])
    board.battery(2800000)
    board.charger_detect(GPIO0, 11)
    board.otg_port(vbus="/regulator-vcc-host")
    board.panel([
        "G size=70,57 delays=2,150,20,20,20 format=rgb888 lanes=4 flags=0xa03",
        "M clock=24150 horizontal=640,40,2,80 vertical=480,18,2,4 default=1",
    ], init="898050fc65d1f2662e2a025d109129624ec19bef4f3df6f70e0d382887264211", probe=True)
    board.panel_profile("st7703", "38 21 1f 83 12 f1", [
        "G size=52,70 delays=20,96,20,120,20 format=rgb888 lanes=4 flags=0xa03",
        "M clock=50000 horizontal=640,450,70,450 vertical=480,17,5,13 default=1",
    ], init="c0b3d8d711c85d52b43925a1f532f13f56a08b6ce0800b291d263f0aa37af791")
    board.has(links=[
        [PANEL, "vdd-supply", PMIC + "/regulators/LDO_REG8"],
        [PANEL, "iovcc-supply", PMIC + "/regulators/LDO_REG8"],
    ])
    board.has([["/rk817-sound", "simple-audio-card,name", "rk817_int"]])
    board.speaker(headroom=4)
    pad = "/retrogame_joypad_s2_f1"
    board.has([
        [pad, "compatible", "rocknix-singleadc-joypad"],
        [pad, "joypad-name", "r36s_Gamepad"],
        [pad, "joypad-vendor", "1"],
        [pad, "joypad-product", "4488"],
        [pad, "joypad-revision", "392"],
        [pad, "invert-absx", ""],
        [pad, "invert-absy", ""],
        [pad + "/mode", "linux,code", "316"],
    ])
