from board_checks import EMMC, GPIO0, GPIO3, PANEL, TF1, TF2, UART5, EeClone


def check(dtb, fdt, check_device_tree):
    board = EeClone(dtb, fdt, check_device_tree)
    board.identity("Game Console R36S V20", "gameconsole,r36s-v20")
    board.console(UART5)
    board.mmc_numbers(EMMC, TF1, TF2)
    board.card_slots(TF1, TF2)
    board.card_rails(always_on=False)
    # The card in TF1 counts as always there, and the board has no eMMC.
    board.has([[TF1, "non-removable", ""], [EMMC, "status", "disabled"]])
    board.absent(TF1, "cd-gpios")
    board.battery(2808000)
    board.charger_detect(GPIO3, 5)
    board.otg_port(vbus="/vcc_host")
    board.panel([
        "G size=153,85 delays=20,20,20,120,20 format=rgb888 lanes=4 flags=0xa03",
        "M clock=30000 horizontal=640,150,50,150 vertical=480,20,6,12 default=1",
        "M clock=30000 horizontal=640,150,40,135 vertical=480,20,6,12",
    ], init="34cf191188f53d3ea73387b6ba3bab605f0d0c8694dc9f7376d227de672020fe", probe=True)
    board.panel_profile("nv3051d", "30 52 01 30 52 02 fe 52 02", [
        "G size=153,85 delays=20,20,20,120,20 format=rgb888 lanes=4 flags=0xe03",
        "M clock=30000 horizontal=640,168,8,161 vertical=480,16,2,14 default=1",
        "M clock=30000 horizontal=640,46,2,44 vertical=480,16,2,14",
    ], init="ee05de3b4a3a54ca2de91f5e0db02981af8dd4387aa2345e9b8a2df2566dd380")
    board.has([["/backlight", "default-brightness-level", "200"]])
    board.sound_card("R36S-V20", amplifier=False)
    board.speaker(headroom=2)
    board.volume_ladder()
    board.joypad(enable=12, sticks="2 3 1 0", inverted=["absx", "absy"])
    board.gpios(
        (PANEL, "reset-gpios", GPIO3, 15, 1),
        ("/vcc18-lcd0", "gpio", GPIO0, 13, 0),
        ("/vcc_host", "gpio", GPIO3, 4, 0),
        ("/joypad/sw13", "gpios", GPIO3, 10, 1),
        ("/joypad/sw20", "gpios", GPIO3, 12, 1),
        ("/joypad/sw21", "gpios", GPIO3, 14, 1),
    )
