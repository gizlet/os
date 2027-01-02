from device_tree import DeviceTree


def check(dtb, fdt, check_device_tree):
    tree = DeviceTree(dtb, fdt, check_device_tree)
    compatible = fdt(dtb, "/", "compatible", "s").split()
    assert "rockchip,rk3566" in compatible, f"unexpected compatible: {compatible}"
    model = fdt(dtb, "/", "model")
    assert model.startswith("Anbernic RG353"), f"unexpected model: {model}"
    check_device_tree(dtb, {
        "properties": [
            ["/mmc@fe2b0000", "status", "okay"],
            ["/mmc@fe2b0000", "card-detect-delay", "800"],
            ["/mmc@fe2b0000", "no-1-8-v", ""],
            ["/mmc@fe2c0000", "status", "okay"],
            ["/mmc@fe2c0000", "card-detect-delay", "800"],
            ["/mmc@fe2c0000", "no-1-8-v", ""],
            ["/mmc@fe000000", "status", "okay"],
            ["/mmc@fe000000", "cap-sd-highspeed", ""],
            ["/mmc@fe000000", "sd-uhs-sdr50", ""],
            ["/mmc@fe000000", "no-mmc", ""],
            ["/mmc@fe000000", "no-sd", ""],
            ["/serial@fe650000", "status", "okay"],
            ["/serial@fe660000", "status", "okay"],
            ["/gpu@fde60000", "status", "okay"],
            ["/vop@fe040000", "status", "okay"],
            ["/dsi@fe060000", "status", "okay"],
            ["/i2c@fdd40000/pmic@20", "system-power-controller", ""],
            ["/sdio-pwrseq", "compatible", "mmc-pwrseq-simple"],
            ["/sdio-pwrseq", "clock-names", "ext_clock"],
            ["/adc-joystick", "status", "disabled"],
            ["/adc-mux", "status", "disabled"],
            ["/mux-controller", "status", "disabled"],
            ["/gpio-keys-control", "status", "disabled"],
            ["/pwm-vibrator", "status", "disabled"],
            ["/adc-keys/button-mode", "linux,code", "316"],
            ["/adc-keys/button-mode", "press-threshold-microvolt", "41000"],
            ["/rocknix-singleadc-joypad", "compatible", "rocknix-singleadc-joypad"],
            ["/rocknix-singleadc-joypad", "amux-count", "4"],
            ["/rocknix-singleadc-joypad", "gizlet,adc-mode-key", ""],
            ["/rocknix-singleadc-joypad", "invert-absx", ""],
            ["/rocknix-singleadc-joypad", "invert-absy", ""],
            ["/gizlet-usb-ports/port-otg", "label", "otg"],
            ["/gizlet-usb-ports/port-otg", "default-mode", "disabled"],
            ["/gizlet-usb-ports/port-host", "label", "host"],
            ["/gizlet-usb-ports/port-host", "default-mode", "host"],
        ],
        "links": [
            ["/i2c@fdd40000/pmic@20/charger", "monitored-battery", "/battery"],
            ["/syscon@fdc20000/io-domains", "vccio3-supply", "/i2c@fdd40000/pmic@20/regulators/LDO_REG5"],
            ["/syscon@fdc20000/io-domains", "vccio4-supply", "/i2c@fdd40000/pmic@20/regulators/LDO_REG8"],
            ["/syscon@fdc20000/io-domains", "vccio6-supply", "/i2c@fdd40000/pmic@20/regulators/LDO_REG7"],
            ["/mmc@fe2b0000", "vqmmc-supply", "/i2c@fdd40000/pmic@20/regulators/LDO_REG5"],
            ["/mmc@fe2c0000", "vqmmc-supply", "/i2c@fdd40000/pmic@20/regulators/LDO_REG8"],
            ["/mmc@fe000000", "vqmmc-supply", "/i2c@fdd40000/pmic@20/regulators/LDO_REG1"],
        ],
    })
    assert fdt(dtb, "/gizlet-usb-ports/port-otg", "modes", "s").split() == ["disabled", "device"]
    assert fdt(dtb, "/gizlet-usb-ports/port-otg", "controllers", "s").split() == ["fcc00000.usb"]
    assert fdt(dtb, "/gizlet-usb-ports/port-host", "modes", "s").split() == ["host"]
    assert fdt(dtb, "/gizlet-usb-ports/port-host", "controllers", "s").split() == [
        "fd000000.usb",
        "fd880000.usb",
        "fd8c0000.usb",
    ]
    # All three panel supply names must point to vcc3v3_lcd0_n so U-Boot panel fixup
    # works seamlessly in both directions (nv3051d v1 <-> st7703 v2).
    lcd_phandle = fdt(dtb, "/regulator-vcc3v3-lcd0", "phandle", "u")
    for prop in ("vdd-supply", "iovcc-supply", "vcc-supply"):
        assert fdt(dtb, "/dsi@fe060000/panel@0", prop, "u") == lcd_phandle, f"panel {prop}"
    # Verify R1/R2 shoulder button pinout per vertical (V/VS) vs horizontal (M/P/PS) layout.
    gpio3_phandle = fdt(dtb, "/pinctrl/gpio@fe760000", "phandle", "u")
    is_horiz = any(m in compatible for m in ("anbernic,rg353p", "anbernic,rg353ps", "anbernic,rg353m"))
    if is_horiz:
        assert fdt(dtb, "/rocknix-singleadc-joypad/sw16", "gpios", "u").split() == [gpio3_phandle, "12", "1"]
        assert fdt(dtb, "/rocknix-singleadc-joypad/sw17", "gpios", "u").split() == [gpio3_phandle, "11", "1"]
        assert fdt(dtb, "/sound", "simple-audio-card,name") == "rk817_ext"
        assert fdt(dtb, "/sound", "simple-audio-card,pin-switches") == "Internal Speakers"
        vcc3v3_phandle = fdt(dtb, "/i2c@fdd40000/pmic@20/regulators/DCDC_REG4", "phandle", "u")
        assert fdt(dtb, "/audio-amplifier", "VCC-supply", "u") == vcc3v3_phandle
        assert fdt(dtb, "/gizlet-audio", "speaker-headroom-default-db", "u") == "0"
        assert fdt(dtb, "/gizlet-audio", "speaker-headroom-stock-min-db", "u") == "0"
    else:
        assert fdt(dtb, "/rocknix-singleadc-joypad/sw16", "gpios", "u").split() == [gpio3_phandle, "11", "1"]
        assert fdt(dtb, "/rocknix-singleadc-joypad/sw17", "gpios", "u").split() == [gpio3_phandle, "12", "1"]
        assert fdt(dtb, "/sound", "simple-audio-card,name") == "rk817_int"
        tree.absent("/sound", "simple-audio-card,pin-switches")
        assert fdt(dtb, "/gizlet-audio", "speaker-headroom-default-db", "u") == "4"
        assert fdt(dtb, "/gizlet-audio", "speaker-headroom-stock-min-db", "u") == "4"
    assert fdt(dtb, "/gizlet-audio", "speaker-headroom-min-db", "u") == "0"
    assert fdt(dtb, "/gizlet-audio", "speaker-boost-default-db", "u") == "4"
    assert fdt(dtb, "/gizlet-audio", "speaker-boost-stock-max-db", "u") == "6"
    assert fdt(dtb, "/gizlet-audio", "speaker-boost-max-db", "u") == "12"
    # Verify eMMC is present on V/M/P and disabled on VS/PS.
    has_emmc = any(m in compatible for m in ("anbernic,rg353v", "anbernic,rg353p", "anbernic,rg353m"))
    expected_sdhci = "okay" if has_emmc else "disabled"
    assert fdt(dtb, "/mmc@fe310000", "status") == expected_sdhci
    # Verify SDIO Wi-Fi power sequence references RK817 clkout2 (<&rk817 1>).
    rk817_phandle = fdt(dtb, "/i2c@fdd40000/pmic@20", "phandle", "u")
    pwrseq_phandle = fdt(dtb, "/sdio-pwrseq", "phandle", "u")
    assert fdt(dtb, "/sdio-pwrseq", "clocks", "u").split() == [rk817_phandle, "1"]
    assert fdt(dtb, "/mmc@fe000000", "mmc-pwrseq", "u") == pwrseq_phandle
    # Verify CPU and GPU clocks bind to the BL31 ARM SCMI SMC clock provider
    # (matching CONFIG_ARM_SCMI_PROTOCOL + CONFIG_ARM_SCMI_TRANSPORT_SMC + CONFIG_COMMON_CLK_SCMI).
    assert fdt(dtb, "/firmware/scmi", "compatible") == "arm,scmi-smc"
    assert fdt(dtb, "/firmware/scmi", "arm,smc-id", "x") == "82000010"
    scmi_clk_phandle = fdt(dtb, "/firmware/scmi/protocol@14", "phandle", "u")
    cru_phandle = fdt(dtb, "/clock-controller@fdd20000", "phandle", "u")
    for cpu in ("cpu@0", "cpu@100", "cpu@200", "cpu@300"):
        assert fdt(dtb, f"/cpus/{cpu}", "clocks", "u").split() == [scmi_clk_phandle, "0"], cpu
    assert fdt(dtb, "/gpu@fde60000", "clocks", "u").split() == [scmi_clk_phandle, "1", cru_phandle, "27"]
    # Both joysticks need Y-axis polarity matching standard evdev (-Y up, +Y down):
    # ABS_X and ABS_Y are inverted relative to ADC wiring, while ABS_RY is not.
    tree.absent("/rocknix-singleadc-joypad", "invert-absry")
    # TF1 (/mmc@fe2b0000) and TF2 (/mmc@fe2c0000) must stay at 3.3 V 50 MHz HS
    # because vcc_3v3 is always-on and cannot power-cycle 1.8 V-latched UHS cards
    # across warm reboots.
    for mmc in ("/mmc@fe2b0000", "/mmc@fe2c0000"):
        assert fdt(dtb, mmc, "max-frequency", "u") == "50000000"
        assert fdt(dtb, mmc, "no-1-8-v") == ""
        tree.absent(mmc, "sd-uhs-sdr12", "sd-uhs-sdr25", "sd-uhs-sdr50", "sd-uhs-sdr104")
    for ldo in ("LDO_REG5", "LDO_REG8"):
        node = f"/i2c@fdd40000/pmic@20/regulators/{ldo}"
        assert fdt(dtb, node, "regulator-min-microvolt", "u") == "3300000", ldo
        assert fdt(dtb, node, "regulator-max-microvolt", "u") == "3300000", ldo
    # VCCIO6 (sdmmc2m0 Wi-Fi + uart1m1 BT) is fed by fixed 1.8 V LDO_REG7 (vcc_1v8),
    # and the RTL8821CS SDIO interface vqmmc-supply is fixed 1.8 V LDO_REG1 (vcca1v8_pmu).
    for ldo in ("LDO_REG1", "LDO_REG7"):
        node = f"/i2c@fdd40000/pmic@20/regulators/{ldo}"
        assert fdt(dtb, node, "regulator-min-microvolt", "u") == "1800000", ldo
        assert fdt(dtb, node, "regulator-max-microvolt", "u") == "1800000", ldo
    # Wi-Fi SDIO (/mmc@fe000000) keeps upstream sd-uhs-sdr50 so dw_mmc executes
    # CMD19 360-degree sample-phase tuning at 50 MHz on fixed 1.8 V VCCIO6
    # (no-1-8-v and higher UHS modes must stay absent).
    tree.absent("/mmc@fe000000", "sd-uhs-sdr12", "sd-uhs-sdr25", "sd-uhs-sdr104", "sd-uhs-ddr50", "no-1-8-v")
    # Verify PSCI CPU_SLEEP idle state is wired to all four cores and bogus
    # regulator-boot-on flags are absent on rails not enabled by RK817 OTP.
    assert fdt(dtb, "/cpus/idle-states/cpu-sleep", "compatible") == "arm,idle-state"
    assert fdt(dtb, "/cpus/idle-states/cpu-sleep", "arm,psci-suspend-param", "x") == "10000"
    cpu_sleep_phandle = fdt(dtb, "/cpus/idle-states/cpu-sleep", "phandle", "u")
    for cpu in ("cpu@0", "cpu@100", "cpu@200", "cpu@300"):
        assert fdt(dtb, f"/cpus/{cpu}", "cpu-idle-states", "u") == cpu_sleep_phandle, cpu
    for reg in (
        "/regulator-vcc3v3-lcd0",
        "/regulator-vcc-wifi",
        "/i2c@fdd40000/pmic@20/regulators/LDO_REG4",
        "/i2c@fdd40000/pmic@20/regulators/LDO_REG8",
        "/i2c@fdd40000/pmic@20/regulators/BOOST",
    ):
        tree.absent(reg, "regulator-boot-on")
