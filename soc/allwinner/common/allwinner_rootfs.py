"""What the root filesystems of the H700 and A133 cards share. Their rootfs_checks.py call check()."""


def check(rootfs, drop_in):
    """DROP_IN is the name of the SoC's file in each unit's .service.d directory."""
    units = "usr/lib/systemd/system"
    # Below these voltages a device shuts down or does not start.
    rootfs.contains(f"{units}/gizlet-power.service.d/{drop_in}", "GIZLET_POWER_CRITICAL_UV=3350000")
    rootfs.contains(f"{units}/gizlet-boot-guard.service.d/{drop_in}", "GIZLET_BOOT_LOW_UV=3450000")
    # Mainline Cedrus stateless V4L2 hardware video decoder (built-in, no firmware needed).
    rootfs.has_builtin("kernel/drivers/staging/media/sunxi/cedrus/sunxi-cedrus.ko")
