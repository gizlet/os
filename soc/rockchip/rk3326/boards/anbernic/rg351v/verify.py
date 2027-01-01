from board_checks import GPIO0, GPIO2, OTG, OTG_PHY, OTG_PORT, PMIC, TF1, TF2, UART2, Board


def check(dtb, fdt, check_device_tree):
    board = Board(dtb, fdt, check_device_tree)
    board.identity("Anbernic RG351V", "anbernic,rg351v")
    board.console(UART2)
    board.mmc_numbers(TF2, TF1)
    board.card_slots(TF1, TF2)
    board.card_rails(always_on=True)
    board.has([[TF2, "disable-wp", ""]])
    board.battery(3500000)
    board.charger_detect(GPIO0, 11)
    board.has([[PMIC + "/charger", "rockchip,resistor-sense-micro-ohms", "10000"]])
    board.panel([
        "G size=52,70 delays=2,1,20,120,20 format=rgb888 lanes=4 flags=0xe03",
        "M clock=25500 horizontal=640,104,2,104 vertical=480,13,2,5 default=1",
    ], init="cbe5698d25e42d93e2bed2f112db2394322252752947b0d5fa53f7fbb963b4cd", probe=True)
    board.panel_profile("st7703", "38 21 1f 83 12 f1", [
        "G size=52,70 delays=20,96,20,120,20 format=rgb888 lanes=4 flags=0xa03",
        "M clock=50000 horizontal=640,450,70,450 vertical=480,17,5,13 default=1",
    ], init="c0b3d8d711c85d52b43925a1f532f13f56a08b6ce0800b291d263f0aa37af791")
    board.speaker(headroom=4)
    board.gpios(("/rk817-sound", "simple-audio-card,hp-det-gpios", GPIO2, 22, 1))

    # An internal USB hub connects the gamepad, the Wi-Fi and the outer port, so this port is always a host.
    board.has([
        [OTG, "status", "okay"],
        [OTG, "dr_mode", "host"],
        [OTG_PHY, "status", "okay"],
        [OTG_PORT, "label", "otg"],
        [OTG_PORT, "modes", "host"],
        [OTG_PORT, "default-mode", "host"],
        [OTG_PORT, "controllers", "ff300000.usb"],
        [PMIC + "/regulators/LDO_REG9", "regulator-name", "vcc_wifi"],
        [PMIC + "/regulators/LDO_REG9", "regulator-always-on", ""],
        [PMIC + "/regulators/OTG_SWITCH", "regulator-name", "otg_switch"],
        [PMIC + "/regulators/OTG_SWITCH", "regulator-boot-on", ""],
        [PMIC + "/regulators/OTG_SWITCH/regulator-state-mem", "regulator-off-in-suspend", ""],
    ], [
        [OTG, "phys", OTG_PHY],
        [OTG, "vbus-supply", PMIC + "/regulators/OTG_SWITCH"],
        [PMIC, "vcc9-supply", PMIC + "/regulators/BOOST"],
    ])
    board.absent(OTG, "usb-role-switch", "role-switch-default-mode")
    board.absent(PMIC + "/regulators/OTG_SWITCH", "regulator-always-on")
    # The gamepad's driver also runs the motor, in place of the stock pwm-vibrator node.
    board.has([["/rg351v-oshpb-joypad", "compatible", "anbernic,rg351v-oshpb-joypad"]])
    board.absent("/vibrator", "compatible")
