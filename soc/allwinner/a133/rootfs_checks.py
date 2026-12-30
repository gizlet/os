"""What only the A133 card has in its root filesystem. rootfs_test.py uses this file."""

import allwinner_rootfs
from rootfs import output

# A choice of board on the boot partition, which an update keeps.
FORCED_BOARD = "force-sun50i-a133-trimui-brick-pro"


def check(rootfs):
    allwinner_rootfs.check(rootfs, drop_in="a133.conf")
    rootfs.contains("usr/lib/udev/rules.d/80-gizlet-volume-keys.rules", 'ATTRS{name}=="gpio-keys-vol"')
    rootfs.has_builtin(
        "kernel/drivers/mfd/axp20x.ko",
        "kernel/drivers/mfd/axp20x-i2c.ko",
        "kernel/drivers/input/misc/axp20x-pek.ko",
        "kernel/drivers/power/supply/axp20x_battery.ko",
        "kernel/drivers/power/supply/axp20x_usb_power.ko",
        "kernel/drivers/iio/adc/axp20x_adc.ko",
        "kernel/drivers/input/keyboard/gpio_keys.ko",
        "kernel/drivers/input/joystick/trimui-i2c-joypad.ko",
        "kernel/sound/soc/sunxi/sun4i-codec.ko",
        "kernel/drivers/gpu/drm/panel/panel-generic-dsi.ko",
        "kernel/drivers/gpu/drm/sun4i/sun6i_mipi_dsi.ko",
        "kernel/drivers/pwm/pwm-sun50i-a100.ko",
        "kernel/net/rfkill/rfkill-gpio.ko",
    )
    check_xr829(rootfs)
    check_powervr(rootfs)


def check_xr829(rootfs):
    """The XR829: Wi-Fi over SDIO, and Bluetooth over a UART that xr829-bt-up brings up."""
    rootfs.has_firmware("xr829/boot_xr829.bin", "xr829/fw_xr829.bin", "xr829/fw_xr829_bt.bin", "xr829/sdd_xr829.bin")
    wifi = rootfs.modprobe("sdio:c00v0A9Ed2282")
    assert "/xradio_wlan.ko" in wifi, f"xradio_wlan.ko missing for XR829 SDIO modalias: {wifi}"
    bluetooth = rootfs.modprobe("tty-ldisc-15")
    assert "/hci_uart.ko" in bluetooth, f"hci_uart.ko missing for N_HCI line discipline: {bluetooth}"
    rootfs.has_programs("usr/lib/gizlet/xr829-bt-up", "usr/lib/gizlet/gizlet-xr829-bt")
    program = rootfs.path / "usr/lib/gizlet/xr829-bt-up"
    assert "AArch64" in output("readelf", "-h", program), "xr829-bt-up is AArch64"
    assert "INTERP" not in output("readelf", "-lW", program), "xr829-bt-up must be static"
    rootfs.contains("usr/lib/udev/rules.d/90-gizlet-xr829-bt.rules", "gizlet-xr829-bt.service")
    rootfs.contains("usr/lib/systemd/system/gizlet-xr829-bt.service", "ExecStart=/usr/lib/gizlet/gizlet-xr829-bt")


def check_powervr(rootfs):
    """The PowerVR GPU, whose Vulkan driver has to be opted into, by services too."""
    rootfs.has_firmware("powervr/rogue_22.102.54.38_v1.fw", "powervr/rogue_22.67.54.30_v1.fw", "powervr/rogue_22.68.54.30_v1.fw")
    modules = rootfs.modprobe("powervr")
    assert "/powervr.ko" in modules, f"powervr.ko missing: {modules}"
    rootfs.contains("etc/modprobe.d/powervr.conf", "options powervr exp_hw_support=1")
    rootfs.contains("usr/lib/systemd/system.conf.d/60-gizlet-powervr.conf",
                    "[Manager]", "DefaultEnvironment=PVR_I_WANT_A_BROKEN_VULKAN_DRIVER=1")
    assert not (rootfs.path / "etc/environment.d/60-gizlet-powervr.conf").exists(), \
        "PowerVR opt-in must configure systemd system services, not user-only environment.d"
