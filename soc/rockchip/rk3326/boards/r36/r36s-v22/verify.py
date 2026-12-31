from board_checks import GPIO0, PMIC, TF1, TF2, UART2, Board


def check(dtb, fdt, check_device_tree):
    board = Board(dtb, fdt, check_device_tree)
    board.identity("Game Console R36S V22", "gameconsole,r36s-v22")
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

    # OTG 5 V VBUS is gated by GPIO0_PB7 (pin 15, active-high); PWM0 must stay disabled.
    board.otg_port(vbus="/regulator-vcc-host", modes=("disabled", "host"))
    board.gpios(("/regulator-vcc-host", "gpio", GPIO0, 15, 0))
    board.has([
        ["/regulator-vcc-host", "compatible", "regulator-fixed"],
        ["/regulator-vcc-host", "regulator-name", "vcc_host"],
        ["/regulator-vcc-host", "enable-active-high", ""],
        ["/pwm@ff200000", "status", "disabled"],
        ["/odroidgo3-joypad", "compatible", "rocknix-singleadc-joypad"],
        ["/usb@ff340000", "status", "okay"],
        ["/usb@ff350000", "status", "okay"],
    ], [
        ["/regulator-vcc-host", "vin-supply", PMIC + "/regulators/BOOST"],
        ["/regulator-vcc-host", "pinctrl-0", "/pinctrl/usb-vbus/vcc-host-h"],
    ])
    board.absent("/odroidgo3-joypad", "pwms", "pwm-names", "rumble-boost-weak", "rumble-boost-strong")
    board.absent(PMIC + "/regulators/OTG_SWITCH", "regulator-name", "regulator-boot-on")
    board.absent(PMIC + "/regulators/LDO_REG9", "regulator-name")
    board.absent("/r36-wifi-power", "compatible")
