# RK915 SDIO Wi-Fi

The RK3326 build fetches the [AveyondFly RK915 archive](https://github.com/AveyondFly/rk915/tree/e2fd61651c272aab7bd7e76ba05e5682d7c1d211)
by digest. Its driver source includes a GPLv2 license. The two firmware
blobs match the DC35V AURKNIX installation. Confirm their redistribution
terms separately before publishing an image.

The module is built against the same kernel as the card. The patch
updates Kbuild, mac80211 callbacks, timer, wakeup and syscore APIs for
Linux 7.1.2. It uses the kernel firmware loader and checks the sizes of
the required images and optional calibration data before copying them.
The RK3326 [MMC patch](../../soc/rockchip/rk3326/kernel/rk915-sdio.patch)
limits the short CIS and clock workarounds to the host marked
`rockchip,rk915-sdio`. For a board using this radio, configure the
SDIO reset and wake lines and keep power in suspend. Test reconnect
after resume on the actual board.

The root filesystem test checks the firmware digests and resolves the
device modalias with modprobe. This does not exercise radio hardware.
