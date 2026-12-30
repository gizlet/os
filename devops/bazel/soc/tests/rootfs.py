"""An unpacked root filesystem: what rootfs_test.py and the SoCs' rootfs_checks.py ask of it."""

import card


def output(*command):
    return card.run(*command, capture_output=True, text=True).stdout


class Rootfs:
    """The root filesystem in the directory PATH. RELEASE is its kernel's."""

    def __init__(self, path, release):
        self.path, self.release = path, release

    def contains(self, name, *settings):
        """Asserts that the file NAME has each of SETTINGS in it."""
        text = (self.path / name).read_text()
        for setting in settings:
            assert setting in text, f"/{name} lacks {setting}"

    def has_files(self, *names):
        for name in names:
            assert (self.path / name).is_file(), f"/{name}"

    def has_programs(self, *names):
        for name in names:
            assert (self.path / name).stat().st_mode & 0o111, f"/{name} is executable"

    def has_enabled(self, *wants):
        """Asserts that systemd starts the units WANTS, as in "multi-user.target.wants/ssh.service"."""
        for link in wants:
            assert (self.path / "etc/systemd/system" / link).is_symlink(), f"{link} is enabled"

    def has_disk_mounter(self, prefix):
        """Asserts the parts that mount a second card and the internal storage."""
        self.has_programs(f"usr/lib/gizlet/{prefix}-mount-disk", "usr/bin/systemd-mount")
        self.has_files("usr/bin/grep", f"usr/lib/systemd/system/{prefix}-disk@.service", "usr/lib/systemd/system/media.mount")

    # --- The kernel's drivers

    def has_builtin(self, *drivers):
        """Asserts that the kernel has DRIVERS built in, named as in modules.builtin."""
        self.contains(f"usr/lib/modules/{self.release}/modules.builtin", *drivers)

    def modprobe(self, alias, *options):
        """The modules that ALIAS loads, in order."""
        return output("modprobe", "-d", self.path, "-S", self.release, *options, "--show-depends", alias)

    def has_firmware(self, *names):
        """Asserts that the files NAMES are in /usr/lib/firmware and that no link leads out of it."""
        firmware = (self.path / "usr/lib/firmware").resolve()
        for name in names:
            file = (firmware / name).resolve()
            assert file.is_relative_to(firmware), f"firmware escapes /usr/lib/firmware: {name}"
            assert file.is_file() and file.stat().st_size > 0, f"missing firmware {name}"

    def has_rtl8821cs(self):
        """Asserts that the RTL8821CS starts its Bluetooth before its Wi-Fi, which probes the shared chip."""
        plan = self.modprobe("sdio:c07v024CdC821", "-C", self.path / "etc/modprobe.d")
        assert "/rtw88_8821cs.ko" in plan, f"rtw88_8821cs.ko missing for RTL8821CS SDIO modalias: {plan}"
        assert "/hci_uart.ko" in plan, f"hci_uart.ko missing from RTL8821CS softdep: {plan}"
        assert plan.index("/hci_uart.ko") < plan.index("/rtw88_8821cs.ko"), f"hci_uart.ko must load before rtw88_8821cs.ko: {plan}"
        assert "disable_lps_deep=y" in plan, f"disable_lps_deep=y missing from modprobe plan: {plan}"
        self.contains("etc/modprobe.d/gizlet-rtw88.conf", "disable_lps_deep=y", "softdep rtw88_8821cs pre: hci_uart")
