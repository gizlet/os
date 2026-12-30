from board_checks import EMMC, GPIO0, GPIO2, GPIO3, PANEL, TF1, TF2, UART5, EeClone


def check(dtb, fdt, check_device_tree):
    board = EeClone(dtb, fdt, check_device_tree)
    board.identity("R36MAX2 (1024x768)", "gameconsole,r36max-1024")
    board.console(UART5)
    board.mmc_numbers(EMMC, TF1, TF2)
    board.card_slots(TF1, TF2)
    board.card_rails(always_on=False)
    board.battery(2867000)
    board.charger_detect(GPIO3, 5)
    board.otg_port(vbus="/vcc_host", route="r36-usb-route")
    board.panel([
        "G size=153,85 delays=20,20,20,120,20 format=rgb888 lanes=4 flags=0xa03",
        "M clock=62000 horizontal=1024,90,80,80 vertical=768,16,8,8 default=1",
    ], init="cdd83d9a745d7804a39316113685d6a239a930e3d7b99bea45bb75f3bde1ca1e", probe=False)
    board.sound_card("R36MAX2", amplifier=True)
    board.speaker(headroom=0)
    board.volume_ladder(mute=800000)
    board.joypad(enable=11, sticks="3 2 0 1", inverted=["absx", "absry"])
    board.has([
        ["/backlight", "default-brightness-level", "200"],
        ["/rk817-sound-amplified", "simple-audio-card,pin-switches", "Internal Speakers"],
        ["/vbus-wifi-regulator", "regulator-always-on", ""],
        ["/vbus-wifi-regulator", "regulator-min-microvolt", "3300000"],
    ])
    board.gpios(
        (PANEL, "reset-gpios", GPIO3, 27, 1),
        ("/vcc18-lcd0", "gpio", GPIO3, 3, 0),
        ("/vibrator", "enable-gpios", GPIO0, 15, 0),
        ("/vbus-wifi-regulator", "gpio", GPIO0, 1, 1),
        ("/r36-usb-route", "select-gpios", GPIO0, 7, 0),
        ("/gpio-leds/gamepad-red", "gpios", GPIO2, 2, 0),
        ("/gpio-leds/gamepad-green", "gpios", GPIO2, 1, 0),
        ("/gpio-leds/gamepad-blue", "gpios", GPIO2, 0, 0),
    )
