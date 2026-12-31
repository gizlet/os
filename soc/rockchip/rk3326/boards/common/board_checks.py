"""What the checks of the RK3326 boards share.

A board's verify.py makes a Board from the arguments of its check(), calls the
checks that hold for the board with the board's values, and checks what only
this board has with has(), gpios() and absent().
"""

from device_tree import DeviceTree, init_sha256

PMIC = "/i2c@ff180000/pmic@20"
TF1, TF2, EMMC = "/mmc@ff370000", "/mmc@ff380000", "/mmc@ff390000"
OTG, OTG_PHY = "/usb@ff300000", "/syscon@ff2c0000/usb2phy@100/otg-port"
OTG_PORT = "/gizlet-usb-ports/port-otg"
PANEL = "/dsi@ff450000/panel@0"
SARADC = "/saradc@ff288000"
UART2, UART5 = "/serial@ff160000", "/serial@ff178000"
GPIO0, GPIO2, GPIO3 = "/pinctrl/gpio@ff040000", "/pinctrl/gpio@ff260000", "/pinctrl/gpio@ff270000"


class Board(DeviceTree):
    def identity(self, model, compatible):
        assert self.read("/", "model") == model
        assert self.read("/", "compatible", "s").split()[0] == compatible

    def console(self, uart):
        """The kernel's console, ttyS2, is on UART."""
        pins = {UART2: "/pinctrl/uart2-m1/uart2m1-xfer", UART5: "/pinctrl/uart5/uart5-xfer"}[uart]
        self.has([["/aliases", "serial2", uart], [uart, "status", "okay"]], [[uart, "pinctrl-0", pins]])

    # --- Storage

    def mmc_numbers(self, *nodes):
        """The kernel calls NODES mmc0, mmc1 and so on."""
        self.has([["/aliases", f"mmc{number}", node] for number, node in enumerate(nodes)])

    def card_slots(self, *slots):
        """SLOTS stay at 3.3 V and 50 MHz: a card left in a UHS-I mode, at 1.8 V, does not answer after a warm reboot."""
        self.has([[TF1, "disable-wp", ""]])
        for slot in slots:
            self.has([[slot, "status", "okay"], [slot, "max-frequency", "50000000"], [slot, "no-1-8-v", ""]])
            self.absent(slot, "sd-uhs-sdr12", "sd-uhs-sdr25", "sd-uhs-sdr50", "sd-uhs-sdr104")

    def card_rails(self, always_on):
        """LDO_REG5 (vccio_sd) and LDO_REG6 (vcc_sd), which supply TF1, are fixed at 3.3 V, in suspend too.

        Unless vcc_sd is ALWAYS_ON, it must stay switchable, so that mmc_power_cycle can reset a TF1 card on recovery.
        """
        for rail in (PMIC + "/regulators/LDO_REG5", PMIC + "/regulators/LDO_REG6"):
            self.has([
                [rail, "regulator-min-microvolt", "3300000"],
                [rail, "regulator-max-microvolt", "3300000"],
                [rail + "/regulator-state-mem", "regulator-on-in-suspend", ""],
                [rail + "/regulator-state-mem", "regulator-suspend-microvolt", "3300000"],
            ])
        if always_on:
            self.has([[PMIC + "/regulators/LDO_REG6", "regulator-always-on", ""]])
        else:
            self.absent(PMIC + "/regulators/LDO_REG6", "regulator-always-on")

    # --- Power and USB

    def battery(self, microamp_hours):
        self.has([["/battery", "charge-full-design-microamp-hours", str(microamp_hours)]])

    def charger_detect(self, controller, pin):
        """The PMIC learns from a GPIO that a charger is plugged in."""
        self.gpios((PMIC + "/charger", "dc_det-gpios", controller, pin, 0))
        bank = {GPIO0: 0, GPIO2: 2, GPIO3: 3}[controller]
        assert self.read("/pinctrl/pmic/dc-det", "rockchip,pins", "u").split()[:3] == [str(bank), str(pin), "0"]
        assert self.read("/pinctrl/pmic/dc-det", "phandle", "u") in self.read(PMIC, "pinctrl-0", "u").split()

    def otg_port(self, vbus, route=None, modes=("disabled", "host", "device")):
        """The OTG port supports MODES, and is off until someone picks one.

        VBUS is the regulator that powers what is plugged in. It must not come
        up by itself: the role switch turns it on, or, when the port also
        carries the built-in Wi-Fi, the driver of the device ROUTE.
        """
        self.has([
            [OTG, "status", "okay"],
            [OTG, "dr_mode", "otg"],
            [OTG, "usb-role-switch", ""],
            [OTG, "role-switch-default-mode", "peripheral"],
            [OTG_PHY, "status", "okay"],
            [OTG_PORT, "label", "otg"],
            [OTG_PORT, "default-mode", "disabled"],
            [OTG_PORT, "controllers", "ff300000.usb"],
        ], [
            [OTG, "phys", OTG_PHY],
            ["/" + route if route else OTG, "vbus-supply", vbus],
        ])
        assert self.read(OTG_PORT, "modes", "s").split() == list(modes)
        self.absent(vbus, "regulator-boot-on", "regulator-always-on")
        if route:
            self.has([[OTG_PORT, "internal-role", "wifi"], [OTG_PORT, "route-device", route]])
            self.absent(OTG, "vbus-supply")

    # --- Display

    def panel(self, timing, init, probe):
        """The panel starts with the lines TIMING and sends the sequence whose init_sha256() is INIT.

        With PROBE its driver asks the display who it is and changes to the profile for it.
        """
        self.has([[PANEL, "compatible", "rocknix,generic-dsi"], [PANEL, "gizlet,full-panel-init", ""]])
        if probe:
            self.has([[PANEL, "gizlet,r36s-display-probe", ""]])
        else:
            self.absent(PANEL, "gizlet,r36s-display-probe")
        self._description(PANEL, timing, init)

    def panel_profile(self, name, ids, timing, init):
        """The profile that displays with one of the three-byte IDS get."""
        node = f"{PANEL}/panel-profiles/{name}"
        assert bytes(int(part, 16) for part in self.read(node, "gizlet,display-ids", "bx").split()) == bytes.fromhex(ids)
        self._description(node, timing, init)

    def _description(self, node, timing, init):
        lines = self.lines(node, "panel_description")
        assert lines[:len(timing)] == timing, f"{node}: {lines[:len(timing)]}"
        sent = init_sha256(lines[len(timing):])
        assert sent == init, f"{node}: init sequence {sent}"

    # --- Sound and keys

    def speaker(self, headroom):
        """HEADROOM is how many dB below full scale the speaker stays by default, and at least in the stock range."""
        self.has([
            ["/gizlet-audio", f"speaker-{name}-db", str(value)] for name, value in [
                ("headroom-default", headroom), ("headroom-stock-min", headroom), ("headroom-min", 0),
                ("boost-default", 8), ("boost-stock-max", 8), ("boost-max", 12),
            ]
        ])

    def volume_ladder(self, down=295000, mute=None):
        """The volume keys are a resistor ladder on SARADC channel 2, with the thresholds in microvolts."""
        keys = "/gpio-keys-vol"
        self.has([[keys, "compatible", "adc-keys"], [keys, "autorepeat", ""]])
        assert self.read(keys, "io-channels", "u") == f"{self.read(SARADC, 'phandle', 'u')} 2"
        ladder = [("button-vol-up", 115, 15000), ("button-vol-down", 114, down)]
        if mute:
            ladder.append(("button-mute", 113, mute))
        for button, code, threshold in ladder:
            self.has([
                [f"{keys}/{button}", "linux,code", str(code)],
                [f"{keys}/{button}", "press-threshold-microvolt", str(threshold)],
            ])


class EeClone(Board):
    """A board on ROCKNIX's rk3326-gameconsole-eeclone.dts."""

    def sound_card(self, name, amplifier):
        """The tree has two sound cards: the RK817 drives the speaker itself, or through an external AMPLIFIER."""
        card, unused = "/rk817-sound-simple", "/rk817-sound-amplified"
        if amplifier:
            card, unused = unused, card
            self.has(links=[[card, "simple-audio-card,aux-devs", "/audio-amplifier"]])
            self.gpios(("/audio-amplifier", "enable-gpios", GPIO3, 7, 0))
        self.has([
            [card, "status", "okay"],
            [unused, "status", "disabled"],
            [card, "simple-audio-card,name", name],
        ], [
            [card + "/simple-audio-card,cpu", "sound-dai", "/i2s@ff070000"],
            [card + "/simple-audio-card,codec", "sound-dai", PMIC],
        ])
        self.gpios((card, "simple-audio-card,hp-det-gpios", GPIO2, 22, 0))

    def joypad(self, enable, sticks, inverted):
        """The sticks share SARADC channel 1 through a multiplexer, which GPIO2's pin ENABLE turns on.

        STICKS are its channels for RY, RX, Y and X; INVERTED are the axes whose readings the driver turns round.
        """
        self.gpios(
            ("/joypad", "amux-en-gpios", GPIO2, enable, 1),
            ("/joypad", "amux-a-gpios", GPIO2, 16, 1),
            ("/joypad", "amux-b-gpios", GPIO2, 15, 1),
        )
        assert self.read("/joypad", "io-channels", "u") == f"{self.read(SARADC, 'phandle', 'u')} 1"
        self.has([["/joypad", "amux-channel-mapping", sticks]] + [["/joypad", f"invert-{axis}", ""] for axis in inverted])
