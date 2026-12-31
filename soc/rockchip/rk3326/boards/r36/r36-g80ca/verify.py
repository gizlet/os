from board_checks import EMMC, GPIO3, OTG_PORT, PANEL, TF1, TF2, UART5, EeClone


def check(dtb, fdt, check_device_tree):
    board = EeClone(dtb, fdt, check_device_tree)
    board.identity("Game Console G80C", "gameconsole,g80c")
    board.console(UART5)
    board.mmc_numbers(EMMC, TF1, TF2)
    board.card_slots(TF1, TF2)
    board.card_rails(always_on=False)
    board.has([[EMMC, "status", "disabled"]])
    board.battery(3124000)
    board.charger_detect(GPIO3, 5)
    board.otg_port(vbus="/vcc_host")
    board.has([[OTG_PORT, "unreliable-vbus-detect", ""]])
    st7703 = "34cf191188f53d3ea73387b6ba3bab605f0d0c8694dc9f7376d227de672020fe"
    board.panel([
        "G size=153,85 delays=20,20,20,120,20 format=rgb888 lanes=4 flags=0xa03",
        "M clock=30000 horizontal=640,150,40,135 vertical=480,20,6,12 default=1",
        "M clock=30000 horizontal=640,150,50,150 vertical=480,20,6,12",
    ], init=st7703, probe=True)
    # A 60 Hz mode in this profile would let the Launcher override the stock timing.
    board.panel_profile("st7703-fe5202", "fe 52 02", [
        "G size=153,85 delays=20,20,20,120,20 format=rgb888 lanes=4 flags=0xa03",
        "M clock=30000 horizontal=640,150,50,150 vertical=480,20,6,12 default=1",
    ], init=st7703)
    board.panel_profile("nv3051d", "30 52 01 30 52 02", [
        "G size=153,85 delays=20,20,20,120,20 format=rgb888 lanes=4 flags=0xe03",
        "M clock=30000 horizontal=640,168,8,161 vertical=480,16,2,14 default=1",
        "M clock=30000 horizontal=640,46,2,44 vertical=480,16,2,14",
    ], init="ee05de3b4a3a54ca2de91f5e0db02981af8dd4387aa2345e9b8a2df2566dd380")
    board.has([["/backlight", "default-brightness-level", "200"]])
    board.sound_card("G80C", amplifier=False)
    board.speaker(headroom=4)
    board.volume_ladder()
    board.joypad(enable=11, sticks="2 3 1 0", inverted=["absx", "absy"])
    board.gpios(
        (PANEL, "reset-gpios", GPIO3, 27, 1),
        ("/vcc18-lcd0", "gpio", GPIO3, 3, 0),
        ("/vcc_host", "gpio", GPIO3, 4, 0),
        ("/joypad/sw13", "gpios", GPIO3, 10, 1),
        ("/joypad/sw20", "gpios", GPIO3, 12, 1),
        ("/joypad/sw21", "gpios", GPIO3, 14, 1),
    )
