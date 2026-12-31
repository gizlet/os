# XiFan DC35V

Experimental, manual selection only. On a spare card built with this profile,
select **XiFan DC35V** or put the single line `dc35v.dtb` in
`GIZLETBOOT/dtbs/selection.txt`. Check for `manual-dc35v.dtb` in `uboot.log`.
Keep the original card. GPIO3_D3 panel reset plus 8 GB eMMC overlaps
the R36S V12 clone profile. With 4 GB it overlaps R36MAX2. These two
signals alone cannot identify a DC35V. Keep the existing auto rules.

## Suspend

The boot script adds `mem_sleep_default=s2idle` when the selected file is
`dtbs/dc35v.dtb`. On the tested board, the default deep sleep setting led
to a black screen that required a long press and a fresh boot. With s2idle,
one RTC alarm and two power-key cycles resumed in the same sessions,
and Wi-Fi was available again. The failing deep sleep stage is unknown.
Shallow sleep may use more battery. The idle timeout is unchanged.

After a cold boot, check for `[s2idle] deep` in `/sys/power/mem_sleep`.
Compare the boot ID and suspend counters before and after a power-key
cycle and an idle cycle. Each resume should keep the same boot ID and
increment `/sys/power/suspend_stats/success` without increasing `fail`.

## Board wiring

The [AURKNIX DC35V tree](https://github.com/AveyondFly/distribution_rocknix/blob/c371e7c542ba29cfedb5ce4a8fabf618cb284c8e/projects/ROCKNIX/devices/RK3326/linux/dts/rockchip/rk3326-xifan-dc35v.dts)
and its LED include supply the base board wiring and 640×480 ST7703
Panel 8 DCS initialization stream. The Gizlet overlay replaces the
synthetic upstream modes and decimal waits with clean PX30-divisible
30 MHz timings and hexadecimal waits in [`dc35v-panel.dtsi`](dc35v-panel.dtsi)
(with `gizlet,r36s-display-probe` and `gizlet,full-panel-init`), renames
the SARADC2 volume ladder to `gpio-keys-vol` for `80-gizlet-volume-keys.rules`,
wires `GPIO0_PB7` active-high to `gpio-vibrator`, declares `/gizlet-audio`
for the external amplifier, and uses the shared RK3326 clock and battery
tables, standard SDL controller identity, and RK817 headphone/speaker
routing. Battery capacity is the upstream design estimate. Do not infer
fitted capacity from it.

| Controller | Expected role | Check |
| --- | --- | --- |
| ff370000 | TF system card | SD, root on the Gizlet card |
| ff380000 | SDIO radio | SDIO vendor/device ID and bound Wi-Fi driver |
| ff390000 | Internal flash if fitted | MMC type, sector count, read-only partition mounts |

There is no TF2 storage rule on the radio bus. The eMMC rule delegates to
the [shared mount helper](../../../../../../rootfs/usr/lib/gizlet/gizlet-mount-disk), which uses
`ro` and also `noload` on ext3/4. The three controllers are independent.
The device tree alone cannot establish which chips were populated.

## Evidence from one DC35V

On the original AURKNIX card (20261125, Linux 6.12.79), the active
640×480 mode ran at approximately 60 Hz. Its 24-command DCS
initialization stream matches `dc35v-panel.dtsi` byte for byte and is
checked by SHA-256 in `verify.py`.
The system booted from a 59,638 MiB SD card. The Q72SMB eMMC reported
7,456 MiB and five partitions, all unmounted. Both SDIO functions
reported 0296:5348. The wireless interface used `rk915_sdio` and stayed
up during a 32 MiB eMMC read to /dev/null while SSH transmitted progress.
The radio advertised only 2.4 GHz on this kernel.

Wi-Fi requires the separate RK915 SDIO driver
and a controller-specific MMC quirk. The two firmware files match the
ones on the tested card. Use the full image for testing. Copying the DTB
to an older release will not add the driver or the kernel changes.
A combined Gizlet prototype booted from TF1 on one DC35V. Both SDIO
functions bound to the driver. Wi-Fi stayed connected during a 32 MiB
read from the internal eMMC, whose mounted partitions were read-only.
The prototype predates A/B OS updates. The A/B paths have only been
tested in the boot script harness.

## Read-only hardware checks

On the original Linux firmware, use these checks before switching cards.
They do not mount partitions or change the network. Compare the physical
paths, as MMC numbering may differ between kernels.

```sh
printf 'model: '
tr -d '\000' </proc/device-tree/model
echo
uname -r
for disk in /sys/block/mmcblk*; do
    case "$disk" in *boot*|*rpmb) continue ;; esac
    [ -r "$disk/device/type" ] || continue
    echo "${disk##*/} $(cat "$disk/device/type") $(cat "$disk/device/name")"
    awk '{printf "%.0f MiB\n", $1 / 2048}' "$disk/size"
    readlink -f "$disk/device"
done
for dev in /sys/bus/sdio/devices/*; do
    [ -r "$dev/modalias" ] || continue
    cat "$dev/modalias"
    readlink -f "$dev"
    [ ! -L "$dev/driver" ] || readlink "$dev/driver"
done
for net in /sys/class/net/*; do
    [ -d "$net/wireless" ] || [ -L "$net/phy80211" ] || continue
    echo "${net##*/} $(cat "$net/operstate")"
    readlink -f "$net/device"
    readlink "$net/device/driver"
done
awk '$1 ~ /^\/dev\/mmcblk/ {print $1,$2,$3,$4}' /proc/mounts
```

In Gizlet hardware diagnostics, compare Storage & SDIO with the live Wi-Fi
interface and U-Boot log. A USB network adapter can also provide SSH.
Missing sysfs entries can mean disabled hardware or missing drivers.
Verify cold boot, display, buttons, audio, Wi-Fi traffic while reading an
eMMC file, suspend/resume and shutdown on hardware before claiming support.
