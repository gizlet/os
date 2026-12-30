from board_checks import GPIO0, OTG_PORT, PMIC, TF1, TF2, UART2, Board


def check(dtb, fdt, check_device_tree):
    board = Board(dtb, fdt, check_device_tree)
    board.identity("Game Console R36S V30", "gameconsole,r36s-v30")
    board.console(UART2)
    board.mmc_numbers(TF2, TF1)
    board.card_slots(TF1, TF2)
    board.card_rails(always_on=True)
    board.has([[TF2, "disable-wp", ""]])
    board.battery(3400000)
    board.charger_detect(GPIO0, 11)
    board.panel([
        "G size=52,70 delays=2,1,20,120,20 format=rgb888 lanes=4 flags=0xe03",
        "M clock=29000 horizontal=640,46,2,44 vertical=480,165,2,14 default=1",
        "M clock=29000 horizontal=640,46,2,44 vertical=480,16,2,14",
    ], init="29bb3a98cbf8030f31200199be0805ffa9f5aca2629e5c30c80aed66f59a56bf", probe=True)
    board.panel_profile("st7703", "38 21 1f 83 12 f1", [
        "G size=52,70 delays=10,10,20,0,0 format=rgb888 lanes=4 flags=0xa03",
        "M clock=50000 horizontal=640,450,70,450 vertical=480,17,5,13 default=1",
    ], init="5afdd35b33a0798dff165a89b138da75fba804fd7a5d4f89105419c65ee1f884")
    board.speaker(headroom=2)

    # The built-in Wi-Fi is on the OTG port. r36-wifi-power switches its supply and the port's.
    board.otg_port(vbus=PMIC + "/regulators/OTG_SWITCH", route="r36-wifi-power")
    board.has([
        [OTG_PORT, "route-needs-host-probe", ""],
        ["/r36-wifi-power", "compatible", "gameconsole,r36s-v30-wifi-power"],
        [PMIC + "/regulators/LDO_REG9", "regulator-name", "vcc_wifi"],
        [PMIC + "/regulators/LDO_REG9/regulator-state-mem", "regulator-on-in-suspend", ""],
        ["/usb@ff340000", "status", "okay"],
        ["/usb@ff350000", "status", "okay"],
    ], [
        [PMIC, "vcc9-supply", PMIC + "/regulators/BOOST"],
        ["/r36-wifi-power", "wifi-supply", PMIC + "/regulators/LDO_REG9"],
        ["/r36-wifi-power", "extcon", "/syscon@ff2c0000/usb2phy@100"],
    ])
