"""What the root filesystems of the RK3326 and RK3566 cards share. Their rootfs_checks.py call check()."""


def check(rootfs, drop_in):
    """DROP_IN is the name of the SoC's file in each unit's .service.d directory."""
    units = "usr/lib/systemd/system"
    rootfs.contains("usr/lib/udev/rules.d/80-gizlet-volume-keys.rules", 'ATTRS{name}=="gpio-keys-vol"')
    # The RK817 switches between the speaker and the headphones in software.
    rootfs.has_enabled("multi-user.target.wants/gizlet-audio-jack.service")
    rootfs.has_programs(
        "usr/lib/gizlet/gizlet-audio-jack",
        "usr/lib/gizlet/rockchip-route-audio",
    )
    assert not (rootfs.path / "usr/lib/gizlet/audio-jack.d").exists(), "legacy audio-jack.d must not be installed"
    rootfs.contains(
        f"{units}/gizlet-audio-jack.service.d/{drop_in}",
        "ExecStart=/usr/lib/gizlet/rockchip-route-audio",
        "GIZLET_AUDIO_CONTROL=Playback Mux",
        "GIZLET_AUDIO_HEADPHONE=HP",
        "GIZLET_AUDIO_SPEAKER=SPK",
    )
    # Its charger reports "not charging" on external power. Below these voltages a device shuts down or does not start.
    rootfs.contains(f"{units}/gizlet-power.service.d/{drop_in}",
                    "GIZLET_POWER_NOT_CHARGING_IS_EXTERNAL=1", "GIZLET_POWER_CRITICAL_UV=3260000")
    rootfs.contains(f"{units}/gizlet-boot-guard.service.d/{drop_in}",
                    "GIZLET_POWER_NOT_CHARGING_IS_EXTERNAL=1", "GIZLET_BOOT_LOW_UV=3380000")
