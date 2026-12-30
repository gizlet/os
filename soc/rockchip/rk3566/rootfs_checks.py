"""What only the RK3566 card has in its root filesystem. rootfs_test.py uses this file."""

import rockchip_rootfs

# A choice of board on the boot partition, which an update keeps.
FORCED_BOARD = "force-rg353p"


def check(rootfs):
    rockchip_rootfs.check(rootfs, drop_in="rk3566.conf")
    rootfs.has_disk_mounter("rk3566")
    rootfs.has_programs(
        "usr/lib/gizlet/rk3566-route-audio",
        "usr/lib/gizlet/audio-jack.d/rk817_int",
        "usr/lib/gizlet/audio-jack.d/rk817_ext",
    )
    rootfs.has_builtin(
        "kernel/drivers/firmware/arm_scmi/scmi-core.ko",
        "kernel/drivers/firmware/arm_scmi/scmi-module.ko",
        "kernel/drivers/firmware/arm_scmi/transports/scmi_transport_smc.ko",
        "kernel/drivers/clk/clk-scmi.ko",
        "kernel/drivers/mfd/rk8xx-core.ko",
        "kernel/drivers/mfd/rk8xx-i2c.ko",
        "kernel/drivers/clk/clk-rk808.ko",
        "kernel/drivers/power/supply/rk817_charger.ko",
        "kernel/drivers/regulator/fan53555.ko",
        "kernel/drivers/mmc/core/pwrseq_simple.ko",
        "kernel/drivers/mmc/host/sdhci-of-dwcmshc.ko",
        "kernel/drivers/input/joystick/rocknix-singleadc-joypad.ko",
        "kernel/drivers/input/keyboard/adc-keys.ko",
        "kernel/drivers/input/touchscreen/hynitron_cstxxx.ko",
        "kernel/sound/soc/codecs/snd-soc-rk817.ko",
        "kernel/sound/soc/rockchip/snd-soc-rockchip-i2s-tdm.ko",
        "kernel/drivers/gpu/drm/panel/panel-newvision-nv3051d.ko",
        "kernel/drivers/gpu/drm/panel/panel-sitronix-st7703.ko",
    )
    rootfs.has_rtl8821cs()
