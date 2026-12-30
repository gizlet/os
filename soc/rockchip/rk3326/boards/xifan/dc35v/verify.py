from board_checks import EMMC, GPIO0, GPIO3, PANEL, TF1, TF2, UART2, Board

# The second card controller, TF2 on other boards, has the RK915 Wi-Fi.
RADIO = TF2
PAD = "/rocknix-singleadc-joypad"


def check(dtb, fdt, check_device_tree):
    board = Board(dtb, fdt, check_device_tree)
    board.identity("XiFan DC35V", "xifan,dc35v")
    board.console(UART2)
    board.mmc_numbers(EMMC, TF1, RADIO)
    board.card_slots(TF1)
    board.card_rails(always_on=False)
    board.has([
        [EMMC, "status", "okay"],
        [EMMC, "bus-width", "8"],
        [EMMC, "non-removable", ""],
        [EMMC, "no-sdio", ""],
        [EMMC, "no-sd", ""],
        [RADIO, "status", "okay"],
        [RADIO, "bus-width", "4"],
        [RADIO, "non-removable", ""],
        [RADIO, "rockchip,rk915-sdio", ""],
        [RADIO, "no-sd", ""],
        [RADIO, "no-mmc", ""],
        [RADIO + "/wifi@1", "interrupt-names", "host-wake"],
    ], [
        [RADIO, "mmc-pwrseq", "/sdio-pwrseq"],
    ])
    board.otg_port(vbus="/vcc_host")
    board.panel([
        "G size=52,70 delays=20,20,20,120,20 format=rgb888 lanes=4 flags=0xa03",
        "M clock=30000 horizontal=640,150,50,150 vertical=480,20,6,12 default=1",
        "M clock=30000 horizontal=640,150,40,135 vertical=480,20,6,12",
    ], init="34cf191188f53d3ea73387b6ba3bab605f0d0c8694dc9f7376d227de672020fe", probe=True)
    board.has([
        ["/dsi@ff450000", "status", "okay"],
        ["/rk817-sound", "simple-audio-card,name", "DC35V"],
        ["/rk817-sound", "simple-audio-card,pin-switches", "Internal Speakers"],
    ], [
        [PANEL, "vdd-supply", "/vcc18-lcd0"],
        [PANEL, "iovcc-supply", "/vcc18-lcd0"],
        ["/rk817-sound", "simple-audio-card,aux-devs", "/audio-amplifier"],
    ])
    board.speaker(headroom=0)
    board.volume_ladder(down=280000)
    board.has([
        [PAD, "status", "okay"],
        [PAD, "joypad-name", "r36s_Gamepad"],
        [PAD, "amux-channel-mapping", "3 2 0 1"],
        [PAD + "/sw11", "linux,code", "316"],
        ["/vibrator", "compatible", "gpio-vibrator"],
    ])
    board.gpios(
        (PANEL, "reset-gpios", GPIO3, 27, 1),
        ("/sdio-pwrseq", "reset-gpios", GPIO0, 2, 1),
        ("/vibrator", "enable-gpios", GPIO0, 15, 0),
    )
    # The base tree's debug shell, 1.8 V eMMC mode, legacy SDIO flag and obsolete
    # adc-keys and rumble-gpio bindings are gone.
    board.absent("/chosen", "systemd.debug_shell")
    board.absent(RADIO, "supports-rk912")
    board.absent(EMMC, "mmc-hs200-1_8v")
    board.absent("/adc-keys", "compatible")
    board.absent(PAD, "rumble-gpio")
