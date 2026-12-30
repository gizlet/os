"""What only the H700 card has in its root filesystem. rootfs_test.py uses this file."""

import allwinner_rootfs

# A choice of board on the boot partition, which an update keeps.
FORCED_BOARD = "force-sun50i-h700-anbernic-rg40xx-h"


def check(rootfs):
    allwinner_rootfs.check(rootfs, drop_in="h700.conf")
    rootfs.contains("usr/lib/udev/rules.d/80-gizlet-volume-keys.rules", 'ATTRS{name}=="gpio-keys-volume"')
    rootfs.has_builtin(
        "kernel/drivers/power/supply/axp20x_battery.ko",
        "kernel/drivers/power/supply/axp20x_usb_power.ko",
        "kernel/drivers/iio/adc/axp20x_adc.ko",
        "kernel/drivers/input/keyboard/gpio_keys.ko",
    )
    rootfs.has_rtl8821cs()
