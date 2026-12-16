# Rockchip RK3326 SoC family

The RK3326 image supports RK3326 / PX30 / PX30S handhelds sharing the Hardkernel legacy U-Boot chain — currently the R36 family: R36S (V30 NV3051D and original Panel 0 ST7703 via MIPI DSI ID probing), R36MAX2, R36S V12 (Clone Type 2 With Amplifier, 8 GB eMMC), G80C / G80CA (Clone Type 2), and R36S V20 (Clone Type 1). They share a single Linux 7.1.2 kernel and select their device tree at boot. [R36S V30 tree](boards/r36/r36s-v30/gizlet-r36s-v30.dts) · [R36MAX2 tree](boards/r36/r36-max2/gizlet-r36max-1024.dts) · [R36S V12 tree](boards/r36/r36s-v12/gizlet-r36s-v12.dts) · [G80C / G80CA tree](boards/r36/r36-g80ca/gizlet-g80c.dts) · [R36S V20 tree](boards/r36/r36s-v20/gizlet-r36s-v20.dts)

Each board profile owns its boot identification, device tree, panel profiles, disk rules and hardware checks under `boards/<series>/<model>/`. The SoC build packages the registered profiles into one TF1 image. [New board template](boards/template/README.md) · [Board registry](boards/registry.bzl)

## Writing a card

For an R36S with an ST7703 display, keep the earlier image that includes its panel initialization sequence.

Use the card writers from this release for local updates. They compare the supported model list in the image with the one on the card. For a legacy card they check the machine model recorded by Linux in `gizlet.log` on the boot partition. An older image that reports only “Game Console R36S” can run several panels, so the writer refuses the update. To try the release on a known V30 in that situation, use a spare card and keep the original.

Install the [Gizlet desktop app](https://gizlet.io/install) for macOS or Windows. Download the RK3326 image in the app and use Flash to write a spare microSD card. Keep the stock TF1 as a backup. A full write erases the selected card. For a compatible Gizlet OS card, choose the update that keeps the data partition. [Display support](#display-support)

## Local images and display validation

Build `//targets/sd_image/soc/rockchip/rk3326:gizlet-os-rk3326` with `--config=rk3326`:

```sh
bazel build --config=rk3326 //targets/sd_image/soc/rockchip/rk3326:gizlet-os-rk3326
bazel test --config=rk3326 \
  //devops/bazel/soc:runner_test \
  //soc/rockchip/rk3326:storage_test \
  //soc/rockchip/rk3326:diag_parser_test \
  //targets/sd_image/soc/rockchip/rk3326:image_test \
  //targets/sd_image/soc/rockchip/rk3326:rootfs_test
```

From the source checkout, pass the local `.img` or `.img.gz`, the whole disk, and the operation explicitly:

```sh
devops/scripts/flash.sh --image gizlet-os-rk3326.img --disk /dev/diskN --update
```

On Linux use the whole device reported by `lsblk`. On Windows, use the disk number reported by `Get-Disk` in an elevated PowerShell:

```powershell
.\devops\scripts\flash.ps1 -Image .\gizlet-os-rk3326.img -DiskNumber N -Mode update
```

`--update` / `-Mode update` replaces the boot and system partitions after checking the layout, keeping the data partition, `authorized_keys`, `setup.ini`, `dtbs/selection.txt`, and any custom user DTBs in `dtbs/`. Use `--erase` / `-Mode erase` for a fresh card. Confirm the displayed target before writing. To validate the display, insert the card in TF1 and cold boot to the Launcher.

## Display support

U-Boot reads the board-revision ADC on SARADC channels 0 (`hwrev`), 1, and 2. On every revision other than `r33s` it also probes internal eMMC (`ff390000`, `gizlet_emmc=yes|no`, `gizlet_emmc_mb`, `gizlet_emmc_size`), stages up to 4 unique factory DTBs and boot configs into DRAM (`0x04000000`) before unbinding `mmc0`, and checks the unpowered LCD reset pin pull-load on `GPIO3_PB7` vs `GPIO3_PD3` (`gizlet_lcd_rst=b7|d3`) — distinguishing 4 GB eMMC R36MAX2 (`gizlet_emmc=yes`, `gizlet_emmc_size=4g`, `gizlet_lcd_rst=d3`), 8 GB eMMC Clone Type 2 R36S V12 (`gizlet_emmc=yes`, `gizlet_emmc_size=8g`, `gizlet_lcd_rst=d3`), Clone Type 1 R36S V20 (`gizlet_emmc=no`, `gizlet_lcd_rst=b7`), and Clone Type 2 G80C / G80CA (`gizlet_emmc=no`, `gizlet_lcd_rst=d3`) without touching `r33s` button lines. The TF1 script runs `gizlet_select` to read `dtbs/selection.txt` (`auto` by default, or a specific `*.dtb` filename inside `dtbs/`). When `dtbs/selection.txt` names an existing file in `dtbs/`, U-Boot loads it directly (matching registered board `root=` parameters such as `/dev/mmcblk1p2` for `r36max-1024.dtb`, or `PARTUUID=36335030-02` for all others); otherwise it runs each model's `detect` values in registry order and falls back to `dtbs/r36s-v30.dtb`. Placing an empty `diag-safe` file on `GIZLETBOOT` disables `cpufreq-dt`, ignores any overclock flags, and forces `/mmc@ff370000` (`no-1-8-v`, `max-frequency = <50000000>`) plus RK817 `LDO_REG5`/`LDO_REG6` (`3300000` µV) to 3.3 V High-Speed mode before `booti` (all shipped RK3326 board trees already lock TF1 and TF2 to 3.3 V 50 MHz High-Speed by default). Each registered board also describes its opt-in CPU and GPU overclock OPP in `board.bzl` and `/gizlet-overclock`; `boot.scr` strips those overclock OPPs before `booti` by default and keeps them only when the empty `overclock-cpu` or `overclock-gpu` flag file is present on `GIZLETBOOT` (toggled from **Settings → Battery** in the Launcher, taking effect on reboot; reflashing or updating the boot partition clears those flags). `gizlet_log` writes `# GIZLET UBOOT LOG v2` (top compatibility KV fields plus `[soc]`, `[pmic]` with direct read-only I2C0 PMIC ID/voltage/rails and pull-up-gated I2C1/I2C2 scans, `[adc]`, `[emmc]`, `[gpio]`, and `[emmc_dtb]` including panel/PMIC/codec summary) to `uboot.log` (including before low-battery halt), and `gizlet_save_emmc` writes any staged `emmc-*.dtb` / `emmc-boot.txt` once on first boot. Legacy U-Boot loads a revision-specific filename from the root directory before running the script, so the image keeps copies of the fallback tree under the 7 expected `rk3326-*.dtb` names in root while isolating all selectable board DTBs under `dtbs/`. [Card facts](card.bzl)

The model guides describe each board’s revision, wiring and panel. [R36S (V30 / ST7703)](boards/r36/r36s-v30/README.md) · [R36MAX2](boards/r36/r36-max2/README.md) · [R36S V12](boards/r36/r36s-v12/README.md) · [G80C / G80CA](boards/r36/r36-g80ca/README.md) · [R36S V20](boards/r36/r36s-v20/README.md)

## Video playback

The RK3326 kernel includes the Rockchip Hantro VPU driver. Gizlet runtime 1 ships GStreamer's `v4l2codecs` plugin, which registers `v4l2slh264dec` when it can access the stateless H.264 decoder. The runtime also includes software decoders for pipelines that use other formats or run without a compatible VPU.

On an existing card, use the card writer's update mode to install the kernel, then update Gizlet runtime 1 through the OS updater.

## TF1 storage

The 464 MiB MBR image has disk signature `36335030`. Sector sizes are 512 bytes. The boot stages, kernel load address, device tree, UART2 and OTG VBUS configuration follow the reviewed RK3326 / R36S boot chain. The kernel includes its ext4 driver for the data partition. The CPU scales by default from 600 MHz at 0.95 V to 1.296 GHz with schedutil (816–1008 MHz on R36S V20) and the GPU from 200 to 480 MHz with devfreq, along the safe mainline `px30.dtsi` steps, and idle cores and the cluster power down through PSCI on a tickless kernel. Opt-in CPU (up to 1.416 GHz, or 1.2 GHz on R36S V20) and GPU (560 MHz) overclock steps are defined per board in `boards/` and kept only when `overclock-cpu` or `overclock-gpu` is present on `GIZLETBOOT`. The RK3326 image limits schedutil to one clock change every 10 ms, as each change sets `vdd_arm` over the PMIC's I2C bus. [Rate limit](config/gizlet-cpufreq.conf) · [Layout](sdcard.cfg.in) · [Linux configuration](kernel/kernel.config) · [U-Boot commands](boot/boot.cmd.in)

| Start sector | Contents | Use |
| ---: | --- | --- |
| 64 | IDB, DDR initializer and miniloader | RK3326 BootROM |
| 16384 | U-Boot `LOADER` copies | U-Boot loads from `mmc 1:1` |
| 24576 | BL31 `BL3X` copies | Secure firmware |
| 32768 | Partition 1, 64 MiB FAT16 | `boot.scr`, `Image`, `features`, legacy `rk3326-*.dtb` aliases, and `dtbs/` (`selection.txt`, `boards.json`, `r36s-v30.dtb`, `r36max-1024.dtb`, `r36s-v12.dtb`, `g80c.dtb`, `r36s-v20.dtb`) |
| 163840 | Partition 2, 256 MiB allocation | `root=PARTUUID=36335030-02`, the read-only Debian base (SquashFS) |
| 688128 | Partition 3, ext4, `GIZLETDATA`: 128 MiB in the image, extended to the end of the card, filesystem included, by the card writers, or on first boot | Writable installation and user storage, with Gizlet runtime 1 |

`gizlet-data.service` identifies the mounted root device through `/proc/self/mountinfo` and sysfs. It mounts ext4 partition 3 of that same disk, with the image's filesystem UUID `cef58f4f-a7a3-40ac-9cb3-bd8d89aab65f`, at `/data`. Its `device/` directory holds what every local profile shares: installed packages, runtimes, Launcher releases, and in `settings/` the ssh host key, iwd's networks, BlueZ's pairings and the other device settings. `profiles/` holds one directory per [profile](../../../launcher/README.md#profiles). The profile named in `device/boot-profile`, the oldest one without it, or a new one on a fresh card, is bind-mounted at `/run/gizlet/profile`, and its `home/` at `/home`. `/run` and `/tmp` live in RAM, and `/var` is the image's `/var` with a RAM overlay. Boot-time setup only mounts existing filesystems. Formatting and creation of `device/` and `profiles/` happen while building the image; the first boot creates the first profile. The filesystem uses `meta_bg` without `resize_inode` ([sdcard.cfg](sdcard.cfg.in)), so growing it only adds metadata in the new groups and never moves a block. An unmountable, read-only, mismatched or incomplete data partition results in local recovery. `gizlet.log` lists the seconds since boot at each step of the data mount (`gizlet-mount-data steps:`). [Data mounts](../../../rootfs/usr/lib/gizlet/gizlet-mount-data) · [Units](../../../rootfs/usr/lib/systemd/system)

### The card in a computer

The desktop Launchers open a Gizlet OS card in a computer and read and write its data partition directly. The boot partition's `features` file, one name a line and replaced with the boot partition by any image write, says what they may do. This image writes `card-inbox`, for changes in `device/inbox/` (Gizlet OS 0.5.0), and `card-install`, for apps installed directly (0.5.2). A card without `card-inbox` can be viewed but not changed until the desktop writes a newer image. On the data partition a desktop writes only:

- apps, installed, updated and uninstalled through the handheld's own installer's steps: `device/packages/apps/<id>/` and its intermediate names (`.install-…`, `.old-<id>`, `.remove-…`), `device/store/origins.json`, and `device/store/pending.json` while it replaces an app. Earlier desktops also wrote the apps to star on Home to `launcher/inbox-stars` and `device/inbox-stars`, which the handheld now deletes unread;
- `device/inbox/`, for services and system updates, which need the handheld to install them, and for apps from desktop apps made before direct installs;
- each profile's `home/`, for files.

It reads `device/info.json`, `device/inbox/results.json`, the installed packages, `device/store/origins.json`, `device/boot-profile` and each `profiles/<id>/profile.ini`, and touches nothing else.

| Path | Written by | Holds |
| --- | --- | --- |
| `features` (boot partition) | The image | `card-inbox` and `card-install` |
| `device/packages/apps/<id>/` | Desktop or handheld | An installed app: folders 0755, files 0755 when executable and 0644 otherwise, the entry 0755, all root's; `device/packages/` and `device/packages/apps/` 0711 when the install creates them. The handheld gives the app its user at the next boot |
| `profiles/<id>/home/` | Desktop or handheld | Files every app of the profile shares: the home user and group, 1000:1000 (`gizlet-home`), folders 2770 and files 0660 |
| `device/store/origins.json` | Desktop or handheld | The Store repository, GitHub's id for it, the version and channel of each app or service installed from the Store |
| `device/store/pending.json` | Desktop or handheld | The origin an install is about to record and the replaced version's stamp, until the install is finished |
| `profiles/<id>/launcher/inbox-stars`, `device/inbox-stars` | Earlier desktops or inbox | The apps earlier versions starred on Home. The inbox at every boot and the Launcher when it starts delete them unread |
| `device/inbox/plan.json` | Desktop | The changes to make, in order: uninstalls, installs and updates, then at most one system update |
| `device/inbox/<id>-<version>-<target>-<tier>.gzl` | Desktop | A package to install, named as the Store names release assets |
| `device/inbox/system-<tag>/` | Desktop | An offline system update laid out as `<site>/assets/releases/<tag>/`: `manifest.json`, `manifest.json.sig`, the Runtime image and the Launcher bundle |
| `device/inbox/results.json` | Handheld | How each change of the latest plan ended: `done`, `rejected` or `deferred` to the next boot, with a reason; an install done but not starred on Home has the code `star` |
| `device/info.json` | Handheld | The model, the targets and tier packages must match, the base, Launcher and Runtime release tags, the system update channel, the plan schema it applies, and `"unprivileged": true` where apps and services run without root |

The inbox is root's and private: its files are mode 0600 and its folders 0700. While a desktop writes, it clears the valid bit (`EXT2_VALID_FS`) in the data filesystem's superblock and sets it again when done. `gizlet-mount-data` runs `e2fsck -p` before mounting a data filesystem without that bit or with the error bit (`EXT2_ERROR_FS`), as a card pulled out of a computer mid-write has it, and logs it in `gizlet.log` (`data filesystem checked …`, the `e2fsck:` lines and the `checked=` step). Exit 0 or 1 mounts it; anything else goes to local recovery. At every boot, once `/data` is mounted, `gizlet-inbox.service` first finishes what an install or removal cut short, as `gizlet` does before any change to apps: it deletes staging and removal folders, puts back or deletes `.old-<id>`, and records or drops the origin in `pending.json` by whether the installed `manifest.json` is still the one it names. A card pulled out of a computer mid-install thus boots with the old version or the new one, each with its origin. It then moves `device/inbox-stars` into the profile the boot mounted, makes the plan's changes beside the session, deletes what the plan does not name, and writes `device/info.json`. The files a desktop writes are root's, as the handheld's are: `origins.json`, `pending.json` and the stars files 0600, and the inbox's folders 0700. Whatever an older desktop or Launcher left, `gizlet service boot` sets every owner and mode apps and services need at each boot, before they start. [Users and permissions](../../../launcher/README.md#users-and-permissions) · [Changes from a computer](../../../launcher/README.md#changes-from-a-computer) · [Inbox unit](../../../rootfs/usr/lib/systemd/system/gizlet-inbox.service)

## Additional disks

The R36S V30 and G80C storage rules match their device trees and second card slot on `ff380000.mmc`. The largest FAT, exFAT or ext2/3/4 filesystem mounts at `/media/tf2`. [R36S V30 disk rule](boards/r36/r36s-v30/90-r36s-v30-disks.rules) · [G80C disk rule](boards/r36/r36-g80ca/90-r36-g80c-disks.rules)

The R36MAX2, R36S V12 and R36S V20 storage rules match their device trees and handle both the second card slot on `ff380000.mmc` and internal eMMC on `ff390000.mmc`. The second card mounts at `/media/tf2`. Supported eMMC partitions mount read-only at `/media/emmc/p<number>`, with journal replay disabled for ext3/4. On the tested R36MAX2 factory layout, `p3` holds EmuELEC and `p4` holds its data. All models use the same mount helper to exclude the running system disk. [R36MAX2 disk rules](boards/r36/r36-max2/90-r36-max2-disks.rules) · [R36S V12 disk rules](boards/r36/r36s-v12/90-r36-v12-disks.rules) · [R36S V20 disk rules](boards/r36/r36s-v20/90-r36-v20-disks.rules)

To map these disks to other directories, create `/data/device/settings/r36-disks.conf` with the desired entries and reboot. The helper also accepts the earlier `r36s-disks.conf` when the new file is absent. Each path is a direct child of `/media`. Use distinct names made of letters, digits, hyphens and underscores.

```ini
tf2=/media/games
emmc=/media/internal
```

## Installing apps

Apps come as `.gzl` packages. Copy one to the handheld and install it over ssh; it appears on the launcher's home screen, where A starts it. Packages, where apps live and how they run are described in the [launcher](../../../launcher/README.md#apps).

```sh
scp io.gizlet.overeaten-0.1.0-aarch64-unknown-linux-gnu-lite.gzl root@DEVICE:/tmp/
ssh root@DEVICE gizlet install /tmp/io.gizlet.overeaten-0.1.0-aarch64-unknown-linux-gnu-lite.gzl
ssh root@DEVICE gizlet start io.gizlet.overeaten
```

Press FN to end any app and return to the launcher. Select and Start belong to the app.

## Installing an entry

On the third partition install a trusted executable at, for example, `device/bin/launcher`. Give it executable mode. Write `device/boot.ini` in the following format. From the running OS the same file is `/data/device/boot.ini`. The entry belongs to the device, so every profile boots it.

```ini
[boot]
entry=bin/launcher
```

The file limit is 4096 bytes. The grammar accepts one `[boot]` section with one `entry=` assignment, empty lines and full-line `#` comments. Each path component accepts ASCII letters, digits, `.`, `_`, `+` and `-`. Use a relative path and real directories under `/data/device`. The Booter rejects absolute paths, `.` and `..` components, symlinks, nonregular files and files without executable mode. It executes the selected file directly with `/data/device` as the working directory. A static AArch64 Linux executable or a `#!/bin/sh` script works with this base system. A `boot.ini` entry runs with local root privileges. Restrict write access to the installation tree and trust the card. Apps and Store services the Launcher starts run as users of their own, without root. [Users and permissions](../../../launcher/README.md#users-and-permissions)

The following example installs a local smoke-test program from the recovery shell. A fresh card has no `boot.ini`, so it starts the factory Launcher from the read-only rootfs. Installing a signed [Launcher release](../../../launcher/README.md#updating-the-launcher-and-cli) makes it available at the next boot. `/usr/bin/gizlet` uses the CLI from the release selected at boot, including when `boot.ini` selects a custom entry. The launcher runs against Gizlet runtime 1 and draws on the LCD with OpenGL ES 3.0 on the GPU (Panfrost) through DRM: a home screen, settings for Wi-Fi, ssh, brightness, volume, battery, the A/B swap and the language, and a button test. Deleting `boot.ini` restores the managed Launcher as the boot entry. `/usr/lib/gizlet/launcher-release start --probe` prints what the selected Launcher detects. [Launcher](../../../launcher)

```sh
mkdir -p /data/device/bin
printf '%s\n' '#!/bin/sh' 'echo hello-from-card' > /data/device/bin/hello
chmod 755 /data/device/bin/hello
printf '%s\n' '[boot]' 'entry=bin/hello' > /data/device/boot.ini.new
mv /data/device/boot.ini.new /data/device/boot.ini
sync
exit
```

`gizlet-session.service` runs the configured application on the kernel console, on this board UART2 at 1500000 8N1; the launcher draws on the LCD's `tty1`. No getty runs. The kernel prints on UART2 only (`boot.scr` leaves out `console=tty0` and sets `vt.global_cursor_default=0`; fbcon still binds the framebuffer, as `fbcon=map:1` leaves the R36MAX2 black). From early boot `gizlet-splash.service` draws the boot splash on `/dev/fb0`, holding `tty1` in graphics mode, until the Launcher asks it to finish over `/run/gizlet-splash.sock` right before it opens the display; a custom `boot.ini` entry and the recovery shell stop it first, and it ends by itself after 45 seconds. An invalid `boot.ini`, a failed exec or an application return prints a diagnostic and opens the local `recovery#` shell. Exiting that shell retries the configuration. Treat this root console and ssh as trusted development access. [Session unit](../../../services/session/gizlet-session.service) · [Boot session](../../../services/session/boot-session)

## Network

Each board declares its physical external USB ports in `/gizlet-usb-ports` with explicit per-port `modes` (`disabled` / `host` / `device`, or fixed `host`) and `default-mode`, managed at boot (`gizlet-usb-mode.service`) and runtime via `gizlet-usb-mode` and persisted per port under `/data/device/settings/usb-modes/<port-id>`. Both V30 (onboard RTL8188EU, `0bda:0179`, powered from the PMIC's LDO9 `vcc_wifi`, with `r36-wifi-power` owning both `vcc_wifi` and `otg_switch`) and R36MAX2 (onboard AIC8800DC, `a69c:88dc`, behind `r36-usb-route` GPIO0_A7 mux + `vcc_host`) default to `disabled` so the external OTG port stays at 0 V and routes the controller to onboard Wi-Fi; switching explicitly to `host` cuts onboard Wi-Fi and enables 5 V VBUS for external peripherals, while switching to `device` keeps VBUS off and binds the ConfigFS CDC-NCM gadget (on V30, `r36-wifi-power/mode = device` keeps `vcc_wifi` at 3.3 V with `regulator-on-in-suspend` and strictly soft-disconnects RTL8188EU via `REG_SYS_FUNC = 0x03`, refusing with an error instead of powering off LDO9 if a cable collision prevents enumeration). `iwd` never alters USB hardware routing. Boards without shared onboard Wi-Fi (G80C/G80CA, R36S V12, R36S V20) also default to `disabled` (`USB_ROLE_NONE`, VBUS off, no host scan) so booting with a computer cable never back-feeds 5 V, and switch explicitly to `host` or `device` when needed. The kernel keeps `cfg80211`, `mac80211` and `rfkill` built in and builds hardware Wi-Fi and USB Ethernet drivers as loadable modules with their firmware under `/usr/lib/firmware`: Realtek `rtl8xxxu` (RTL8188EU/FU, RTL8723AU/BU, RTL8188CU/8192CU/8192EU/8192FU, RTL8710BU), `rtw88` (RTL8723DU/DS/CS, RTL8821AU/CU/CS, RTL8822BU/BS/CU/CS, RTL8812AU/8814AU), `rtw89` (RTL8851BU, RTL8852AU/BU/CU), staging `r8723bs` (SDIO RTL8723BS), out-of-tree `aic8800dc` and `esp32_usb` (ESP-Hosted USB, `303a:4002`), MediaTek (`mt7601u`, `mt76x0u`, `mt76x2u`, `mt7921u`), Ralink (`rt2500usb`, `rt73usb`, `rt2800usb`), Atheros (`ath9k_htc`), and common USB Ethernet / tethering drivers (`r8152`, `ax88179_178a`, `cdc_ether`, `cdc_ncm`, `rndis_host`, `ipheth` and others). `usb-modeswitch` and `usb-modeswitch-data` (with a Realtek `0bda:1a2b` profile under `/usr/share/usb_modeswitch/0bda:1a2b`) switch ZeroCD / driver-disk USB Wi-Fi adapters (such as RTL8188GU / RTL8710BU and RTL8811CU/8821CU) out of mass-storage mode into WLAN mode automatically on attach and resume. The base installs iwd and OpenSSH's sshd. The read-only base cannot enable units, so `gizlet-switch wifi|ssh on|off` keeps the choice on the data partition and `gizlet-switches.service` starts what is on at boot: Wi-Fi defaults to on on a fresh card (seeded by `gizlet-mount-data` on first boot and preserved across updates once changed), while ssh stays off until turned on in the launcher's settings or `setup.ini`. iwd keeps its networks on the data partition, and starting it starts `systemd-resolved`, which does not start beside `gizlet-data.service`. To prepare a card without the launcher, put `setup.ini` on the FAT boot partition: `wifi_ssid=` and `wifi_passphrase=` save that network and turn Wi-Fi on at every boot, `ssh=on` turns ssh on and `timezone=Asia/Shanghai` sets the time zone; without the file nothing changes. The clock comes from the RK817 RTC at boot and from network time (`systemd-timesyncd`) once Wi-Fi is connected, asking `time.apple.com` and then `ntp.aliyun.com`. The time zone starts at UTC until a public IP region is detected or a zone is chosen in the launcher's Date & Time settings: `/etc/localtime` links to `/run/gizlet-localtime`, which `gizlet-switch timezone` points at the active zone and which is linked again at every boot. The device is named `gizlet-` and the last four hex digits of its Wi-Fi adapter's MAC address, such as `gizlet-a1b2`, or of another network adapter's without one, and `gizlet` without any. `gizlet-hostname.service` sets the name at boot and again when udev adds a network adapter, as the USB Wi-Fi may appear later. Another name can be chosen in the launcher's System settings or over ssh with `gizlet-switch hostname NAME` (one DNS label, lowercased; an empty name goes back to the default), and is kept on the data partition. While Wi-Fi is on, `systemd-resolved` answers for `NAME.local` by multicast DNS, so `ssh root@gizlet-a1b2.local` reaches the device without knowing its address. [Setup](../../../rootfs/usr/lib/gizlet/gizlet-setup) sshd accepts only the public keys in `authorized_keys` on the FAT boot partition, with no passwords, and keeps its host key on the data partition. [ssh keys](../../../rootfs/usr/lib/gizlet/gizlet-ssh) · [Switches](../../../rootfs/usr/lib/gizlet/gizlet-switch)

The kernel builds in TUN devices and policy routing for IPv4 and IPv6 (`CONFIG_TUN`, `CONFIG_IP_MULTIPLE_TABLES`, `CONFIG_IPV6_MULTIPLE_TABLES`), so a background service that routes traffic, such as TailSplit, can create its own interface through `/dev/net/tun` and steer traffic to it with its own routing table and `ip rule`s. [Linux configuration](kernel/kernel.config)

## Bluetooth

The R36S V30 has no Bluetooth radio of its own, and the R36MAX2's onboard AIC8800DC (`a69c:88dc`) exposes an LE-only Bluetooth controller while onboard Wi-Fi is on (usable for BLE gamepads and keyboards, not A2DP audio). USB Bluetooth controllers on the OTG port work with the kernel's `btusb` module, and ESP32-S31 Wi-Fi + dual-mode Bluetooth OTG modules running ESP-Hosted (`303a:4002`) work with the out-of-tree `esp32_usb` module (configured with `options esp32_usb radio_service=bt` in `/usr/lib/modprobe.d/esp-hosted.conf` so both `wlan0` and dual-mode `hci0` come up together over one USB connection). The kernel builds in the Bluetooth core with LE (`CONFIG_BT`, `CONFIG_BT_LE`) and `CONFIG_UHID` for BlueZ's HID-over-GATT keyboards and gamepads, and loads `btusb` (with Realtek and MediaTek support) or `esp32_usb` on demand after the root filesystem is mounted. Plugging a controller in creates `hci0`; udev then pulls in `bluetooth.target`, which starts BlueZ's `bluetoothd` and BlueALSA's `bluealsa` (`-S -p a2dp-source`). Without a controller neither runs. Pair and connect speakers, gamepads and keyboards from **Settings → Bluetooth** in the Launcher, or with `bluetoothctl` and `btmgmt` from the recovery shell or ssh; pairings live in `device/settings/bluetooth` and per-speaker BlueALSA volumes in `device/settings/bluealsa` on the data partition. Besides standard class E0/01/01 controllers such as an ESP32-S3 running the `gizlet/otg-device` `ble` firmware (`303a:40e0`, LE only) and ESP-Hosted (`303a:4002`, dual-mode), `/usr/lib/firmware` carries firmware for common Realtek (`rtl_bt/`) and MediaTek MT7921/MT7920 USB Bluetooth dongles and Wi-Fi/BT combo chips. [Linux configuration](kernel/kernel.config) · [Packages](../../../rootfs/packages.json)

## Audio

`gizlet-system-ui.service` runs `launcher-release start --system-ui` from boot (so OTA Launcher updates also update it). It reads the `gpio-keys-vol` volume keys, which udev names `/dev/input/gizlet-volume-keys`, as well as USB HID volume keys (such as inline USB-C headset buttons), and changes the active audio output's volume in 5% steps on a press or hold — BlueALSA A2DP volume while a Bluetooth speaker is routed, the active USB Audio mixer (or ALSA `softvol` fallback for mixerless DACs) while a USB Audio device is routed, otherwise the RK817 master volume — toggles mute on `KEY_MUTE` while remembering the previous level, and draws the top-center volume capsule onto the kernel-reserved `vopb` `WIN1` hardware overlay (`/dev/gizlet-osd`) above any foreground app. The same service draws the FN system menu on that overlay and keeps apps playing in the background (see the [Launcher's README](../../../launcher/README.md)). On older kernels without `/dev/gizlet-osd`, it keeps adjusting volume silently and FN ends the app as before. It stays active across foreground app changes and custom boot entries. On an older card updated over the air, starting the updated Launcher starts the volume listener in a transient system service for the session and its games. [Input rule](config/80-gizlet-volume-keys.rules) · [Service](../../../services/system-ui/gizlet-system-ui.service)

`/etc/asound.conf` symlinks to `/run/gizlet-asound.conf`, which always routes the default device so that several programs play at once, such as a game and an app playing in the background. Onboard, it is a `dmix` on the discovered RK817 card (normally `hw:0,0`, 44.1 kHz, shared with casting's onboard half). When a USB Audio playback device (`snd-usb-audio`, such as an OTG USB-C headset or DAC) is attached and neither casting nor a Bluetooth A2DP speaker owns the route, `gizlet-system-ui` and the Launcher automatically route `/run/gizlet-asound.conf` to it using a `dmix` whose format, channels, and sample rate are probed from `/proc/asound/cardN/streamD` (aligned to 20 ms / 80 ms USB periods, with `plughw` fallback for exotic formats and an ALSA `softvol` control when the DAC lacks a hardware playback mixer), unmuting on attach and pausing playback when unplugged. When a Bluetooth A2DP speaker is connected on a card with both `bluealsa` in the base system and `libasound_module_pcm_bluealsa.so` in Runtime 1, the Launcher routes sound to it; BlueALSA plays one program at a time, so the system UI service turns that route into a `dmix` on the third `snd-aloop` substream (`hw:Loopback,0,2`; casting uses the first and the Bluetooth remote's voice mic the second) and runs `alsaloop` from `hw:Loopback,1,2` to the speaker. If `alsaloop` keeps stopping, the route goes straight to the speaker, one program at a time. Disconnecting the speaker routes sound back to USB Audio (if attached) or onboard. Each route change tells running apps to open their sound device again (`output`).

The RK3326 image enables `gizlet-audio-jack.service` with its RK817 mixer settings. On startup and on each jack change, `r36-route-audio` selects the onboard non-USB/non-Loopback card (`ALSA_CARD`) so `gizlet-audio-jack` addresses the RK817 card directly (`amixer -c`) even if a USB Audio device is attached at boot, setting `Playback Mux` to `HP` for headphones or `SPK` for the speaker. `boot.scr` passes `snd_soc_core.pmdown_time=150` so ASoC powers down the RK817 codec path 150 ms after PCM close rather than Linux's 5 s default, cutting off idle DAC/amplifier noise quickly. [Board settings](config/gizlet-audio-jack.conf) · [Service](../../../services/audio-jack/gizlet-audio-jack.service)

## Sleep

`gizlet-power` suspends the R36S to RAM (`deep`, through PSCI) after the launcher's Sleep on Battery or Sleep While Charging time without input (`sleep_after` and `sleep_after_charging` in `power.ini`, 5 minutes and never by default; plugging in or unplugging counts as use), dimming the screen 15 s before, on a press of the power key, or from the power menu's Sleep. The power key wakes it. It arms `/sys/power/wakeup_count` first, so a wakeup event while it gets ready cancels the sleep and turns the screen back on. Both card slots are powered from the RK817's LDO6 (`vcc_sd`), and the card-detect line of an empty TF2 slot is pulled up to that rail. When TF1's controller suspended, it switched the rail off. The line fell, the MMC core took that for an inserted card and held a wakeup event, and every sleep was cancelled. The board tree therefore keeps `vcc_sd` on, as the PMIC already does in sleep. Wi-Fi does not stay connected across sleep: `rtl8xxxu` has no suspend support, so the USB core unbinds it on suspend and binds it again on resume. iwd then reconnects to the network within about a second, and ssh sessions open across a sleep are dropped. `vcc_wifi` stays on. On a V30 board, the battery gauge's counter falls by about 20 mA while asleep, against several hundred milliamps awake. [Power](../../../services/power/power.c) · [Board tree](boards/r36/r36s-v30/gizlet-r36s-v30.dts)

The RK817 reports its charger offline and the battery `Not charging` while it charges. The RK3326 power service configuration treats `Not charging` as external power and enables a 3.26 V critical-voltage failsafe (`GIZLET_POWER_CRITICAL_UV=3260000`) alongside `gizlet-power`'s generic `<= 1%` / `Critical` graceful poweroff. All five RK3326 boards share a single 1S 4.2 V LiPo OCV curve (`3.45 V` = 0%, `3.53 V` = 5% aligned with U-Boot's cold-boot gate, `4.16 V` = 100%, default `200 mΩ` internal resistance) while keeping per-board design capacities, paired with an RK817 kernel patch that smoothly converges discharging SOC downward in the steep low-voltage tail before hardware cutoff. The launcher uses the battery current to distinguish charging from plugged in. [Board settings](config/gizlet-power.conf) · [Shared battery tree](boards/r36/r36-battery-common.dtsi) · [RK817 convergence patch](kernel/rk817-low-voltage-soc.patch)
