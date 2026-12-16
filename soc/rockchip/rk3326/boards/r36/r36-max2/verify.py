import hashlib
import subprocess


def check(dtb, fdt, check_device_tree):
    card = "/rk817-sound-amplified"
    assert fdt(dtb, card, "status") == "okay"
    assert fdt(dtb, "/rk817-sound-simple", "status") == "disabled"
    assert fdt(dtb, card, "simple-audio-card,name") == "R36MAX2"
    assert fdt(dtb, card, "simple-audio-card,aux-devs", "u") == fdt(dtb, "/audio-amplifier", "phandle", "u")
    assert fdt(dtb, card, "simple-audio-card,pin-switches") == "Internal Speakers"
    assert fdt(dtb, card + "/simple-audio-card,cpu", "sound-dai", "u") == fdt(dtb, "/i2s@ff070000", "phandle", "u")
    assert fdt(dtb, card + "/simple-audio-card,codec", "sound-dai", "u") == fdt(dtb, "/i2c@ff180000/pmic@20", "phandle", "u")
    for opp, microvolt in [
        ("opp-600000000", "950000 950000 1350000"),
        ("opp-816000000", "1050000 1050000 1350000"),
        ("opp-1008000000", "1175000 1175000 1350000"),
        ("opp-1200000000", "1300000 1300000 1350000"),
        ("opp-1296000000", "1350000 1350000 1350000"),
        ("opp-1416000000", "1350000 1350000 1350000"),
    ]:
        assert fdt(dtb, f"/opp-table-0/{opp}", "opp-microvolt", "u") == microvolt
    assert fdt(dtb, "/opp-table-0/opp-600000000", "opp-suspend") == ""
    try:
        fdt(dtb, "/opp-table-0/opp-1416000000", "turbo-mode")
    except subprocess.CalledProcessError:
        pass
    else:
        raise AssertionError("opp-1416000000 should drop turbo-mode so boot.scr opt-in works immediately")
    for opp, microvolt in [
        ("opp-200000000", "950000"),
        ("opp-300000000", "975000"),
        ("opp-400000000", "1050000"),
        ("opp-480000000", "1125000"),
        ("opp-560000000", "1150000"),
    ]:
        assert fdt(dtb, f"/opp-table-1/{opp}", "opp-microvolt", "u") == microvolt
    for prop, expected in [
        ("cpu-default-mhz", "1296"),
        ("cpu-overclock-mhz", "1416"),
        ("cpu-active", "0"),
        ("gpu-default-mhz", "480"),
        ("gpu-overclock-mhz", "560"),
        ("gpu-active", "0"),
    ]:
        assert fdt(dtb, "/gizlet-overclock", prop, "u") == expected
    assert fdt(dtb, "/r36-usb-route", "vbus-supply", "u") == fdt(dtb, "/vcc_host", "phandle", "u")
    assert fdt(dtb, "/usb@ff300000", "dr_mode") == "otg"
    assert fdt(dtb, "/usb@ff300000", "usb-role-switch") == ""
    assert fdt(dtb, "/usb@ff300000", "role-switch-default-mode") == "peripheral"
    assert fdt(dtb, "/gizlet-usb-ports/port-otg", "label") == "otg"
    assert fdt(dtb, "/gizlet-usb-ports/port-otg", "modes", "s").split() == ["disabled", "host", "device"]
    assert fdt(dtb, "/gizlet-usb-ports/port-otg", "default-mode") == "disabled"
    assert fdt(dtb, "/gizlet-usb-ports/port-otg", "internal-role") == "wifi"
    assert fdt(dtb, "/gizlet-usb-ports/port-otg", "controllers", "s").split() == ["ff300000.usb"]
    try:
        fdt(dtb, "/vcc_host", "regulator-boot-on")
    except subprocess.CalledProcessError:
        pass
    else:
        raise AssertionError("regulator-boot-on should be absent on /vcc_host so r36-usb-route controls VBUS")
    assert fdt(dtb, "/i2c@ff180000/pmic@20/regulators/LDO_REG5", "regulator-min-microvolt", "u") == "3300000"
    assert fdt(dtb, "/i2c@ff180000/pmic@20/regulators/LDO_REG5", "regulator-max-microvolt", "u") == "3300000"
    assert fdt(dtb, "/i2c@ff180000/pmic@20/regulators/LDO_REG6", "regulator-min-microvolt", "u") == "3300000"
    assert fdt(dtb, "/i2c@ff180000/pmic@20/regulators/LDO_REG6", "regulator-max-microvolt", "u") == "3300000"
    try:
        fdt(dtb, "/i2c@ff180000/pmic@20/regulators/LDO_REG6", "regulator-always-on")
    except subprocess.CalledProcessError:
        pass
    else:
        raise AssertionError("vcc_sd must stay switchable so mmc_power_cycle can reset TF1 cards on recovery")
    assert fdt(dtb, "/mmc@ff370000", "disable-wp") == ""
    for mmc in ("/mmc@ff370000", "/mmc@ff380000"):
        assert fdt(dtb, mmc, "max-frequency", "u") == "50000000"
        assert fdt(dtb, mmc, "no-1-8-v") == ""
        for prop in ("sd-uhs-sdr12", "sd-uhs-sdr25", "sd-uhs-sdr50", "sd-uhs-sdr104"):
            try:
                fdt(dtb, mmc, prop)
            except subprocess.CalledProcessError:
                pass
            else:
                raise AssertionError(f"{prop} should be removed on {mmc}")
    panel = "/dsi@ff450000/panel@0"
    encoded = fdt(dtb, panel, "panel_description", "bx")
    lines = bytes(int(part, 16) for part in encoded.split()).rstrip(b"\0").decode().split("\0")
    assert lines[:2] == [
        "G size=153,85 delays=20,20,20,120,20 format=rgb888 lanes=4 flags=0xa03",
        "M clock=62000 horizontal=1024,90,80,80 vertical=768,16,8,8 default=1",
    ]
    packets = bytearray()
    for line in lines[2:]:
        assert line.startswith("I seq=")
        command, *delay = line.removeprefix("I seq=").split()
        data = bytes.fromhex(command)
        assert 1 <= len(data) <= 2
        assert not delay or (len(delay) == 1 and delay[0].startswith("wait="))
        wait_ms = int(delay[0].removeprefix("wait="), 16) if delay else 0
        packet_type = {1: 0x05, 2: 0x15}[len(data)]
        packets.extend((packet_type, wait_ms, len(data)))
        packets.extend(data)
    assert hashlib.sha256(packets).hexdigest() == "cdd83d9a745d7804a39316113685d6a239a930e3d7b99bea45bb75f3bde1ca1e"
    assert fdt(dtb, panel, "gizlet,full-panel-init") == ""
    assert fdt(dtb, "/aliases", "mmc1") == "/mmc@ff370000"
    serial = fdt(dtb, "/aliases", "serial2")
    assert serial == "/serial@ff178000"
    assert fdt(dtb, serial, "pinctrl-0", "u") == fdt(dtb, "/pinctrl/uart5/uart5-xfer", "phandle", "u")
    assert fdt(dtb, "/backlight", "default-brightness-level", "u") == "200"
    assert fdt(dtb, "/battery", "charge-full-design-microamp-hours", "u") == "2867000"
    for node, prop, controller, pin, polarity in [
        (panel, "reset-gpios", "gpio@ff270000", 27, 1),
        ("/vcc18-lcd0", "gpio", "gpio@ff270000", 3, 0),
        ("/vibrator", "enable-gpios", "gpio@ff040000", 15, 0),
        ("/vbus-wifi-regulator", "gpio", "gpio@ff040000", 1, 1),
        ("/r36-usb-route", "select-gpios", "gpio@ff040000", 7, 0),
        ("/audio-amplifier", "enable-gpios", "gpio@ff270000", 7, 0),
        (card, "simple-audio-card,hp-det-gpios", "gpio@ff260000", 22, 0),
        ("/joypad", "amux-en-gpios", "gpio@ff260000", 11, 1),
        ("/joypad", "amux-a-gpios", "gpio@ff260000", 16, 1),
        ("/joypad", "amux-b-gpios", "gpio@ff260000", 15, 1),
        ("/gpio-leds/gamepad-red", "gpios", "gpio@ff260000", 2, 0),
        ("/gpio-leds/gamepad-green", "gpios", "gpio@ff260000", 1, 0),
        ("/gpio-leds/gamepad-blue", "gpios", "gpio@ff260000", 0, 0),
        ("/i2c@ff180000/pmic@20/charger", "dc_det-gpios", "gpio@ff270000", 5, 0),
    ]:
        phandle = fdt(dtb, "/pinctrl/" + controller, "phandle", "u")
        assert fdt(dtb, node, prop, "u") == f"{phandle} {pin} {polarity}", (node, prop)
    assert fdt(dtb, "/pinctrl/pmic/dc-det", "phandle", "u") in fdt(dtb, "/i2c@ff180000/pmic@20", "pinctrl-0", "u").split()
    assert fdt(dtb, "/pinctrl/pmic/dc-det", "rockchip,pins", "u").split()[:3] == ["3", "5", "0"]
    saradc = fdt(dtb, "/saradc@ff288000", "phandle", "u")
    assert fdt(dtb, "/vbus-wifi-regulator", "regulator-always-on") == ""
    assert fdt(dtb, "/vbus-wifi-regulator", "regulator-min-microvolt", "u") == "3300000"
    assert fdt(dtb, "/joypad", "io-channels", "u") == f"{saradc} 1"
    assert fdt(dtb, "/joypad", "amux-channel-mapping", "u") == "3 2 0 1"
    for prop in ["invert-absx", "invert-absry"]:
        assert fdt(dtb, "/joypad", prop) == ""
    volume = "/gpio-keys-vol"
    assert fdt(dtb, volume, "compatible") == "adc-keys"
    assert fdt(dtb, volume, "io-channels", "u") == f"{saradc} 2"
    assert fdt(dtb, volume, "autorepeat") == ""
    for child, code, threshold in [("button-vol-up", 115, 15000), ("button-vol-down", 114, 295000), ("button-mute", 113, 800000)]:
        assert fdt(dtb, f"{volume}/{child}", "linux,code", "u") == str(code)
        assert fdt(dtb, f"{volume}/{child}", "press-threshold-microvolt", "u") == str(threshold)
