from board_checks import GPIO0, PMIC, TF1, TF2, UART2, Board


def check(dtb, fdt, check_device_tree):
    board = Board(dtb, fdt, check_device_tree)
    board.identity("Anbernic RG351MP", "anbernic,rg351mp")
    board.console(UART2)
    board.mmc_numbers(TF2, TF1)
    board.card_slots(TF1, TF2)
    board.card_rails(always_on=True)
    board.has([[TF2, "disable-wp", ""]])
    board.battery(3500000)
    board.charger_detect(GPIO0, 11)
    board.otg_port(vbus=PMIC + "/regulators/OTG_SWITCH")
    board.panel([
        "G size=52,70 delays=2,1,20,120,20 format=rgb888 lanes=4 flags=0xe03",
        "M clock=26400 horizontal=640,119,2,119 vertical=480,13,2,5 default=1",
    ], init="cbe5698d25e42d93e2bed2f112db2394322252752947b0d5fa53f7fbb963b4cd", probe=False)
    board.speaker(headroom=4)
    # The RG351MP has no FN button of its own.
    board.absent("/odroidgo3-joypad/sw13", "linux,code")
