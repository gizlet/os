from board_checks import GPIO0, PMIC, TF1, TF2, UART2, Board


def check(dtb, fdt, check_device_tree):
    board = Board(dtb, fdt, check_device_tree)
    board.identity("Example R36 model", "gameconsole,example-model")
    board.console(UART2)
    board.mmc_numbers(TF2, TF1)
    board.card_slots(TF1, TF2)
    board.card_rails(always_on=True)
    board.battery(3000000)
    board.charger_detect(GPIO0, 11)
    board.otg_port(vbus=PMIC + "/regulators/OTG_SWITCH")
    board.speaker(headroom=4)
