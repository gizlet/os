# RK915 SDIO Wi-Fi

The RK3326 build fetches the [AveyondFly RK915 archive](https://github.com/AveyondFly/rk915/tree/e2fd61651c272aab7bd7e76ba05e5682d7c1d211)
by digest. Its driver source is licensed under GPLv2 (installed at
`/usr/share/licenses/rk915/LICENSE`) and ships with the matching
`rk915_fw.bin` and `rk915_patch.bin` firmware blobs for SDIO `0296:5348`
radios (installed under `/usr/lib/firmware/`).

The module is built against the same kernel as the card. The patch
updates Kbuild, mac80211 callbacks, timer, wakeup and syscore APIs for
Linux 7.1.2. It uses the kernel firmware loader and checks the sizes of
the required images and optional calibration data before copying them.
The RK3326 [MMC patch](../../soc/rockchip/rk3326/kernel/rk915-sdio.patch)
limits the short CIS and clock workarounds to the host marked
`rockchip,rk915-sdio`. For a board using this radio, configure the
SDIO reset and wake lines and keep power in suspend. Test reconnect
after resume on the actual board.

The root filesystem test checks the firmware digests, license notice,
and resolves the device modalias with `modprobe`. This does not exercise
radio hardware.
