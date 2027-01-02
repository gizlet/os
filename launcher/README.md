# Gizlet launcher

The launcher on a Gizlet OS card: a home screen with the installed apps, settings and a button test, written in Rust and drawn with [rayui](https://github.com/gizlet/rayui) on raylib. Its program also carries the `gizlet` command that installs and runs apps and installs and controls background services. Its design follows [gizlet/gizlet](https://github.com/gizlet/gizlet)'s frontend.

The Launcher uses a minimum layout of 640×480 logical units. At 1.5× zoom each unit is one pixel on the R36S's 640×480 panel. Wider screens give the layout more width, and taller screens give it more height. The button and display tests use rayui's native scale. [Painter](#drawing-and-controls)

| Page | What it does |
| --- | --- |
| Welcome | First-boot 3D Cover Flow language carousel (`Language::CONCRETE`) followed by a localized GPU welcome animation with procedural audio; shown once on a fresh card (`/data/device/settings/welcome-pending`) and never on OTA upgrades |
| My Pocket | Press `Y` to choose Recent, All, By Platform or List. Recent shows up to eight recently played or installed apps. The platform picker includes [custom launchers](#custom-launchers). |
| Services | Press `A` on a service to see its status, settings and startup controls. |
| Store | Press `Y` to choose a section. In All, press `X` to search by name, GitHub repository or short ID. |
| Settings | Network, Wi-Fi, Bluetooth, Remote Connection (a web page for debugging, and SSH), display, sound, battery, performance (CPU/GPU/RAM clocks, ZRAM, Graphics Driver on Mali-G31 boards, and Speaker Tuning), controls, USB devices (including USB Route and OTG VBUS status), language, date and time, storage, printers, system information, unified Hardware Diagnostics (Button Test, Audio Diagnostics, Screen Test, USB Route, LEDs, and Hardware & Sleep Report) and updates, the Gizlet account and apps' AI, and profiles with optional parental controls |
| Button test | Opened from Settings → System → Hardware Diagnostics; a handheld drawn from primitives that lights up with every button, stick and trigger, plus controller rumble (`A` / `Y` / `L2`/`R2`) and gamepad RGB LED (`X`) testing; hold Back to leave |

In **My Pocket** and the **Store**, press `A` on an app to see details and `B` to go back. Press `Start` on the app or its details page to run it directly. If the app is missing, downloading or unpacking, the Launcher shows a message. Kids mode keeps both `A` and `Start` for launching allowed apps.

`Y` opens the view or section menu from the right, below the title bar. The `Y` key lights up until you choose an item with `A` or dismiss the menu with `Y` or `B`. Below the four views, the Search shortcut opens the list with the keyboard ready. `X` opens filters on supported grids and live search in the text lists. On the search keyboard, `Y` switches between QWERTY and T9 when no word is pending. Finish or cancel the [current spelling](#multilingual-keyboard), then move left from the first column to use the normal list controls on the results.

**Check before installing.** For games that require your own ROM or data, the [Store page](src/ui/store.rs) checks the files required by the version you select. If you switch to a different release, the launcher requests its package metadata. It checks saved bindings and scanned cards’ file indices locally and may read matching files or ZIP entries. It never rescans the card or changes bindings during this check. If a previous scan points to an unplugged card, insert it to check the selected version. You can still install the game if the files are missing, the card is out, or the check is unavailable. Open **My ROMs** to scan a new card.

**Games that cannot start.** [My Pocket](src/app/redesign.rs) and kids mode show playable games first, followed by games waiting for a card or runtime, then those missing required files. The carousel takes up to eight items in this order, with new downloads and unpacks first. Grids keep your chosen sort within each group. Search prioritizes closer matches. Unavailable games turn grey and show a red ⊘ for missing files, an orange card for an unplugged card, or an orange ⊘ for a dropped package waiting for a runtime. The list keeps the symbol beside the name even during search. For a missing ROM, open Details to bind a file or press `Start` on the game and choose the scan action.

**Now Playing.** While an app in the background or a Store service plays or is paused, the dock has a Now Playing button between Store and Settings: the current session's icon with an equalizer that moves while it plays. Focused, the line above the dock shows the title and its source with 播放中 or 已暂停. Back from the FN menu's 回主页，继续播放, the focus starts on it. A opens the Now Playing page: a chip per source beside the title when there are two or more, the cover, title and source, the progress (直播 for a live stream), the playback buttons the app accepts, its music volume, and Open and Close for an app in the background; the list the app reports, such as Live's channels, is on the right. Up and Down move between rows. Left and Right move between buttons, seek 10 seconds on the progress bar, change the volume by 5, switch the source shown on the chips, and go from the last button into the list, where A plays the item. B returns to Home on the button. Kids mode has neither. With `GIZLET_FAKE_DEVICES=1` or on a computer, two made-up sessions stand in for the system UI service. [Now Playing](src/app/now_playing.rs)

Settings lists the categories in groups with their current values, such as the Wi-Fi network and volume. Press A to open a category in a full-width list and B to return. Under **Settings → Display**, Left and Right choose the Dark or Light theme.

Press `A` on an installed app or service to see its name, version, description, type, source, size and ID. An app's details open it, a service's are its controls. Both open its page in the Store when it came from there, and **Uninstall** removes it after asking, as `gizlet uninstall` does: every profile keeps its saves or a service's state. The removal goes through the Store's queue, so the page shows its progress and closes once the package is gone. A gizlet from the Store also shows its **Update channel**: stable and dev, each with the version it offers, and the one followed. See [Update channels](#update-channels). Kids mode has no details. [Details](src/app.rs)

On Gizlet OS it reads the handheld's controls straight from evdev through [gizlet-device-input](https://github.com/gizlet/device-input) (`BTN_EAST` is A, `BTN_SOUTH` is B), and the volume keys change the volume. **Settings → Network** shows whether the device is online and lists each connection—Wi-Fi, USB Internet sharing (through Gizlet Desktop or USB DHCP), Ethernet or a cellular modem—with its address, and the top-right status bar shows the active USB Computer Mode (green while sharing internet, standard while direct-linked, dimmed while waiting) or wired/tethering network icon alongside Wi-Fi; **Settings → Wi-Fi** finds and joins wireless networks independently of USB routing (linking to **Settings → USB** when a shared-bus port is not in Disabled mode); **Settings → Bluetooth** scans, pairs, connects, disconnects and forgets Bluetooth speakers, gamepads and keyboards through BlueZ (`bluetoothctl`, `btmgmt`) while system-wide PipeWire + WirePlumber route A2DP / LE Audio (FastStream, aptX LL, aptX, SBC-XQ, SBC, LC3) live without restarting running apps, showing the active codec and sample rate in **Settings → Sound** and directing volume keys to the active Bluetooth sink. Plugging in a USB Audio headset, DAC or speaker on OTG is automatically prioritized by WirePlumber (below Cast and Bluetooth A2DP, above onboard speaker/3.5mm) with PipeWire cubic volume control and per-`vid:pid` persistence, showing the USB audio output in **Settings → Sound**. **Settings → Display → Screen Cast** discovers AirPlay 1 / AirPlay 2 screens (`_airplay._tcp`) for H.264 mirroring with synchronized ALAC audio, while **Settings → Sound → AirPlay Audio** discovers AirPlay 2 and classic AirPlay 1 RAOP speakers (`_airplay._tcp` & `_raop._tcp`) for audio-only streaming (skipping screen capture and H.264 encoding, syncing speaker volume over RTSP `SET_PARAMETER`, and staying connected when the screen backlight turns off). Wi-Fi and ssh are switched and the time zone and hostname are set with `gizlet-switch`, which keeps the choice across reboots; the clock redraws in a new zone at once. Missing hardware or drivers are shown as such, as for the R36S's battery and sound today. **Settings → USB** controls each physical USB port declared in `/gizlet-usb-ports` explicitly (`Disabled` / `Host` / `Device`, managed via `gizlet-usb-mode`: `Disabled` and `Device` switch directly and persist across reboots, while switchable `Host` checks the cable/UDC interlock, asks to hold A for 2 seconds before enabling 5 V VBUS, and resets safely to `Disabled` on cold boot) and reads `/sys/bus/usb/devices` (excluding internal root hubs) to list each attached USB peripheral's name, `VID:PID`, link speed, bound kernel drivers and exposed interfaces (`wlan*`, `hci*`, `ttyUSB*`, `lp*`, `card*`), refreshing automatically and on demand with Y or the Refresh button. [System](src/system/linux.rs) · [Bluetooth](crates/device/src/bluetooth.rs) · [PipeWire](crates/device/src/pipewire.rs) · [USB](crates/device/src/usb.rs) · [USB Audio](crates/device/src/usb_audio.rs) · [Controls](src/input.rs)

In **Settings → Date & Time → Time Zone**, **Automatic (IP Region)** is enabled by default until a manual time zone is selected. It chooses the IANA time zone for the public IP region detected in Network (using parallel RFC 5389 STUN probes and the embedded RIR allocation table, cached per network for 10 minutes and retried after 30 seconds on incomplete results), and keeps the last time zone while the device is offline. Select a time zone in the list to switch to manual mode.

**Settings → Storage** shows the percentage used, used and total capacity, and available space for the data partition and the mounted TF2 card. The values refresh while the Launcher runs. The usage bar uses a warning color when less than 10% is available.

To copy files with a card reader while the handheld stays on, press A on **Safely Eject TF2 Card**. Leave the card in place until **Safe to remove the TF2 card** appears. If the card is busy, close apps that use it and let file transfers and scans finish, then retry. Reinserting the card mounts it automatically. If you left it in the slot, choose **Remount TF2 Card**. These actions are available outside Kids mode and only for the second card slot. TF1 and internal eMMC stay mounted.

Brightness and volume change on screen at once and reach the device on the system worker. A device report read before the latest change keeps the value shown, so a slider does not jump back while the device catches up. Changes to backlight brightness persist in `/data/device/settings/brightness` (5–100%), and onboard speaker, onboard 3.5 mm headphone, and per-`vid:pid` USB Audio output volumes (including mute state) persist independently in `/data/device/settings/audio-volumes.json`; speaker and headphone levels switch automatically on jack plug/unplug (capping an uninitialized first-ever headphone plug-in to 40%), and restore once per boot so they survive reboots and OTA updates without overriding runtime changes when returning from an app.

Where the mixer control reports its decibel range, the volume moves along a two-slope perceptual curve across up to 48 dB below the hardware ceiling (`0%` is silent; `0%–50%` gives fine steps for quiet rooms, and `50%–100%` lifts mid-to-high levels). Headroom is `0 dB` on headphones, external-amp boards routed via `HP` (`R36MAX2`, `R36S V12`, `RG353M`/`P`/`PS`), Allwinner `DAC` (`H700`, `A133`), and USB Audio, and `4 dB` only on direct RK817 Class-D `SPK` speakers (`R36S V30`/`V22`/`V20`/`G80CA`/`K36`/`RGB10X`/`RGB20S`/`RG351MP`/`RG351V`/`RG353V`/`VS`). On Allwinner H700 boards, onboard volume splits monotonically analog-first across the `Line Out` PGA and `DAC` digital attenuator (writing attenuation before boosting the complementary stage) to preserve DAC resolution at low volumes. For onboard speaker playback, a PipeWire bus-level LADSPA dynamics filter-chain (`gizlet_onboard_sink` with `gizlet_boost:gain_db` `-12..+12 dB` and `gizlet_boost:hpf_hz` `0..400 Hz`, engaging a 2nd-order 200 Hz Butterworth high-pass filter on speakers plus a 2.5 ms lookahead true-peak limiter at `-0.3 dBFS` so micro-speakers stay clean without low-end excursion breakup or inter-sample clipping) engages boost in the upper band (`0 dB` gain and `0 Hz` HPF bypass whenever headphones or Cast are active). PipeWire fixes the system graph clock at `48000 Hz` (`quantum = 1024`, ALSA `headroom = 512`, 4×1024 periods, `15 s` suspend timeout), keeps the onboard ALSA card Route pinned to `1.0` unity gain, and routes Bluetooth A2DP/LE Audio and USB Audio volume through PipeWire `SPA_PARAM_Route` (`save = true`) without letting remote AVRCP hardware-volume handshakes overwrite system sink gain. Each board declares its factory defaults, recommended safe ceiling (warn threshold), and optional hard limits in `/proc/device-tree/gizlet-audio` (parallel to `/proc/device-tree/gizlet-freq`; e.g. H700 boards default `Line Out` to `28/31` = `-4.5 dB` with `29..31` highlighted as high gain, while `TrimUI Brick Pro` routes both speaker and headphone through `HPOUT` with `headphone-default = <7>` for `0 dB` and omits `line-out-*`); boards that omit `/gizlet-audio` leave Debian's stock `alsactl` defaults untouched until overridden in Settings. Under **Settings → Performance → Speaker Tuning**, users can adjust the speaker digital boost ceiling (`0` to `+12 dB` in `2 dB` steps, default `+4 dB`, recommended ceiling `+6 dB`, capped to both the installed rootfs plugin and board `speaker-boost-max-db`), the analog `Line Out` stage (`16..=31`, bounded by board `line-out-{min,max}`) on boards declaring `line-out-*` (Allwinner H700), or the speaker hardware headroom (`-10` to `0 dB`, bounded by board `speaker-headroom-min-db`) on single-stage RK817 boards, and restore board defaults in one click; settings take effect immediately without rebooting and persist in `device/settings/audio-tuning.json` (headphones always stay at `0 dB`, `0 Hz` HPF bypass, and full `line-out-headphone`), with a red high-gain warning when exceeding the board's recommended ceiling. Controls without a dB range, or with less than 12 dB to use, are set by percentage. [Volume](crates/device/src/audio_volume.rs) · [Tuning](crates/device/src/audio_tuning.rs) · [PipeWire](crates/device/src/pipewire.rs)

Moving the focus, opening or closing a page, menu or keyboard, and changing a setting play short tones that the launcher synthesizes; Settings → Sound turns them off. Every volume change, from the slider or the volume keys, plays a tone once the device has the new level, so it is heard at that level. The audio device opens for a sound and closes after eight seconds of quiet, so an idle launcher keeps no audio running. [Sounds: `App::ui_sound`](src/app.rs)

### Wi-Fi IP settings

Open **Settings → Wi-Fi → IP Settings** under the current network or **Settings → Network → Wi-Fi IP Settings**. For a saved network in the scan list, highlight its name and press **X → IP Settings**. These controls work before the network has an IP address.

- **Auto (DHCP)** is the default. Enable **Custom DNS** to keep automatic addressing and specify one or two IPv4 DNS servers.
- **Manual (Static)** takes the device address and subnet mask. For internet access, enter the gateway on the same subnet and a DNS server for name resolution. A local network that only uses IP addresses can leave both blank.
- On the numeric keyboard, **Y** inserts a dot, **X** clears the field, **B** deletes a digit or closes an empty field, and **Start** accepts the value. **B** from the editor discards unsaved edits.

Saving reconnects the current network. The Launcher waits for the expected IPv4 address on that interface. For an open network with IP overrides, iwd 3.8 only loads the profile on automatic connection, so the Launcher briefly cycles that Wi-Fi adapter and checks which network reconnected. If automatic connection was disabled in the profile, the Launcher keeps that preference and reports that the saved settings need autoconnect.

Editing another saved network leaves the active connection and automatic connection priority alone. To restore the defaults, select **Auto (DHCP)**, turn **Custom DNS** off and save. Settings belong to the device's saved iwd network and are removed with **Forget Network**.

## Multilingual keyboard

With focus on a full-screen free-text keyboard, press **Select** to cycle **ABC → 拼音 → かな**; inside the right-side search sidebar in My Pocket and Store (Auto), press the bottom-left **ABC / 拼音 / かな** key on the keypad. This works for profile names, local asset paths, Store searches and live search sidebars. Passwords, PINs, network fields, invite codes and direct links keep their existing literal controls. Each keyboard opens in ABC, where typing pinyin initials still filters the list immediately.

- Move with the D-pad and tap **A** to type a letter. A connected keyboard in text mode can also enter letters.
- **拼音** offers Chinese words in frequency order from a modern offline lexicon, supporting full pinyin, syllable-initial abbreviations (`nh` → 你好, `mnq` → 模拟器), prefix completion (`zhongg` → 中国), and multi-syllable phrasing (`nihaoshijie` → 你好世界, `woxiangwanyouxi` → 我想玩游戏). Use `v` for ü. Choosing a shorter prefix converts only the underlined letters and leaves the rest editable.
- **かな** converts romaji to hiragana, katakana and common kanji words. For example, `nihongo` offers にほんご, ニホンゴ and 日本語. Use `-` for the long vowel in `ge-mu` → ゲーム. Convert one word at a time for kanji.
- **L/R** changes the candidate, **L2/R2** moves faster, and **Y** or **Space** inserts it. From the first candidate, **L** selects the literal spelling. **B** deletes one letter before touching committed text. **X** or **Esc** cancels a draft. Switching languages discards only the draft.
- With a pending word, **Start**, **Enter** or **Done** confirms the candidate and keeps the field open. Without one, the usual submit or search controls apply. A word that exceeds the character limit stays editable.

### Offline input data

The Launcher reuses the shared [`rayui::ime`](https://github.com/gizlet/rayui) composition engine and candidate state, using rayui's default bundled tables so the standard Chinese Pinyin and Japanese romaji data are read-only resources in the same launcher build. The reverse Hanzi-to-pinyin table used by live search remains a separate search index. No input history is saved by the converter. Dictionary notices ship in `/usr/share/licenses/gizlet-launcher/IME-NOTICES.txt` and remain available via `gizlet-launcher --ime-notices`.

## Hardware diagnostics

All hardware diagnostics are unified under **Settings → System → Hardware Diagnostics** (reversible on exit):

- **Hardware Diagnostics (`Page::Diagnostics`)** shows the board model and Device Tree `compatible`, kernel release, CPU policy clocks, `/sys/class/thermal/thermal_zone*` temperatures, battery voltage/current/capacity, and every `/sys/class/leds/*` indicator with its active trigger and brightness. It also includes a four-tab **Hardware & Sleep Info** viewer (`Overview`, `Sleep`, `Hardware`, `Boot`) reading U-Boot board detection (`GIZLETBOOT/uboot.log`), SoC/PMIC/I2C/panel DSI ID/USB/Wi-Fi/SDIO/MMC/SARADC details, `/sys/power/suspend_stats/*`, `/sys/class/wakeup/*` & debugfs `wakeup_sources`, and `gizlet-power` logs; viewing or refreshing the report automatically overwrites the single latest snapshot at `/data/device/diagnostics/hw-report-latest.txt` and `GIZLETBOOT/diagnostics/hw-report.txt` (automatically picked up by Gizlet Desktop's Boot Logs tool). The same redacted report is available in **Remote Connection → System** (`GET /api/diagnostics`, `POST /api/diagnostics/save`) and via `gizlet diag [--json | save]`. The top rows start the resumable **Automatic Test** (operating the Launcher across Settings, Store, installed apps and hardware checks) or the **Manual Test** (guided MFG checks). `gizlet test --status --json` reads the same state. `A` toggles an LED, `X` tests all LEDs, and `Y` (or leaving the page) restores all original LED triggers and brightness. Quick-jump rows open Button Test, Audio Diagnostics, Screen Test, and USB Devices directly. [Diagnostics](src/ui/diagnostics.rs) · [Report](crates/diagnostics/src/report.rs)
- **Audio Diagnostics** (inside Hardware Diagnostics) pauses the Launcher's UI sound player so ALSA `pcm0p` is idle before opening `AudioDiagSession` (suspending PipeWire's onboard card profile only for direct `hw`/`plughw` playback and resuming it when testing `default` through the PipeWire boost chain). Control rows and telemetry adapt to the active codec across RK817 (`Playback Mux` / `Internal Speakers`, `GPIO2_PC6`/`GPIO3_PA7`, `Master`, and RK817 regmap `0x12..=0x4f`) and Allwinner H700/A133 (`DAC`, `Line Out`, `Headphone`, `Speaker`, audio clock, and paginated ALSA simple controls), plus live `Gizlet Boost` and PipeWire active sink/codec info. `A` plays/toggles the selected waveform (including `Dual-Tone Loud` at `-1 dBFS` for distortion testing) or switch, `←`/`→` adjusts values, `B` cancels playback or exits (restoring all modified hardware state before resuming UI sounds), `Y` resets parameters to baseline while keeping direct ALSA ownership intact, `X` appends a complete diagnostic report to `device/diagnostics/audio-snapshots.log`, and `START` saves the tuned boost / `Line Out` / headroom to `device/settings/audio-tuning.json` and updates the session baseline. [Audio Diagnostics](src/ui/audio_test.rs)
- **Screen Test** (inside Hardware Diagnostics) draws native physical-pixel full-screen test patterns (`Red`, `Green`, `Blue`, `White`, `Black`, `Dark Gray (15%)`, `Mid Gray (50%)`, 16-level grayscale, color bars, 1 px grid) with live FPS/resolution/brightness HUD (`L`/`R` adjusts backlight, `X`/`Y` toggles HUD). [Display Test](src/ui/display_test.rs)
- **Button Test** (inside Hardware Diagnostics) tests every button, stick and trigger alongside controller rumble (`A` test burst/pulse, `Y` cycles `Short`/`Pulse`/`Strong+Weak`/`Off`, live proportional `L2` weak / `R2` strong triggers) and gamepad RGB LED zones (`X` cycles colors, zone-by-zone, and marquee); leaving stops rumble and clears LEDs. [Button Test](src/ui/test.rs)
- **USB Devices** (also under Settings → USB Devices) surfaces the active R36 USB OTG / internal Wi-Fi mux route (`GPIO0_A7`), `vcc_host` OTG VBUS regulator state, and attached peripherals. [USB Route](crates/diagnostics/src/usb_route.rs)

## USB storage and the asset index

USB storage needs a system card with the USB storage modules, udev rule and mount service. Launcher OTA alone cannot add those to an older card. Disconnect the computer cable before enabling **Settings → USB → Host**. Switchable ports reset Host on reboot. On R36S V30 and R36MAX2, enabling the external port disconnects onboard Wi-Fi.

The system mounts FAT32, exFAT, ext4 and NTFS filesystems read-only under `/media/usb-<kernel name>` (for example `/media/usb-sda1`). A hub can have multiple disks. Each partition or whole-disk filesystem gets a separate entry in **My ROMs** and can be ejected from **Settings → Storage** or **Settings → USB**. Inserting or removing storage never pops up an automatic scan prompt; only an explicit scan in **My ROMs** or the CLI walks the drive. The device stores the file index and game matches on TF1 by filesystem UUID. A known UUID follows the volume across ports and card readers. Unidentified volumes and conflicting USB copies need manual indexing and can have a temporary index specific to the current attachment. Rebuild the index after changing content or replacing a cloned disk. `gizlet assets scan` includes the mounted drives, and `gizlet assets scan --root /media/usb-sda1` updates just that volume.

Close apps using the drive and finish or cancel the scan. Use **Eject** in **Storage** or **USB** and wait for confirmation before unplugging or changing USB mode. Eject unmounts all managed partitions of one disk. A busy partition can keep the disk attached. Reconnect to mount it again. Physical removal preserves the cached index and offline bindings.

### Offline ROM Index & Local Media

**My ROMs** loads its offline ROM catalog from [`gizlet/rom-index`](https://github.com/gizlet/rom-index): a compiled-in `gizlet-rom-index` crate baseline paired with an optional hidden SquashFS data runtime (`io.gizlet.runtime-rom-index`, exempt from unused-runtime GC). Whenever the user initializes or updates the offline index, the launcher runs a visible 4-stage pipeline (**Update Index → Scan Card → Match ROMs → Write Shells**) that batch-materializes standard Schema 5 `apps/<id>/` shells for matched pure retro ROMs, tags their origins with `managed_by_rom_index = true` (so `Store::updates()` skips them and `rom-index` remains the single update authority), preserves any existing `apps/<id>/icon.png` and `<profile>/apps/<id>/saves/`, and never touches native apps or Ports.

ROM grid browsing makes zero automatic Store icon requests: covers render directly from local SD-card boxart (Tianma G / Pegasus `metadata(.pegasus).txt`, EmulationStation `gamelist.xml`, and standard folder conventions, aspect-preserved on matte cards) or locally installed `icon.png`, with optional muted local preview video playback (0.55 s focus dwell, detail header, and fullscreen lightbox). Opening a game always lands on an offline-safe local detail page with manual single-game **Use Store Art as Icon**, **View in Store**, local cover picker, and in-page **Cover Art Source** / **Auto-Play Local Videos** toggles.

## Profiles

A handheld can have several local profiles, one for each person who plays on it. They need no account or sign-in. The apps and services installed with `gizlet` are shared by every profile. Each profile keeps its own Launcher settings (theme, language, A/B, clock, battery percentage, interface sounds), the recently played order (`recent.ini`), each app's saves and settings, each service's state, the services it starts at boot, and its home folder. Wi-Fi, Bluetooth, ssh, brightness, volume, sleep, the time zone and the hostname belong to the device. [Profiles](crates/base/src/profiles.rs)

| Path | Holds |
| --- | --- |
| `/data` | A link to `/var/lib/gizlet`, the ext4 system state partition (`GIZLETVAR` on 4-partition cards) |
| `/data/device/` | What every profile shares: `packages/apps/<id>/` (3-partition cards), `packages/services/<id>/`, `runtime/`, `launcher-releases/`, `ota/`, `store/`, `inbox/`, `info.json` and the device's `settings/` |
| `/data/device/boot-profile` | The ID of the profile the next boot mounts |
| `/data/device/settings/parental.ini` | The parent PIN's salted hash, the child profiles and the apps each may open. See [Kids mode](#kids-mode) |
| `/data/device/settings/brightness` | Persisted backlight brightness percentage (`5`–`100`), restored once per boot |
| `/data/device/settings/audio-volumes.json` | Persisted onboard and per-USB (`vid:pid`) output volumes and mute states, restored at boot and on USB attach |
| `/data/device/settings/audio-tuning.json` | Persisted onboard speaker tuning (boost ceiling, RK817 headroom, Allwinner `Line Out` level); removed when restored to defaults |
| `/data/device/settings/gpu-driver.ini` | Persisted Mali-G31 graphics driver selection (`driver = mesa` or `driver = g31`), latched per boot by `gizlet-run` into `/run/gizlet/gpu-driver`. On the first boot frame under G31, the session supervises Launcher until `/run/gizlet/gpu-driver-healthy` is recorded after a visible, Panfrost-fault-free frame; on crash, hang, black frame, Panfrost fault, or holding SELECT at boot, the session reverts `/run/gizlet/gpu-driver` and `gpu-driver.ini` to `mesa` and retries immediately |
| `/data/profiles/<id>/profile.ini` | The profile's name and when it was created |
| `/data/profiles/<id>/launcher/` | `settings.ini` and `recent.ini`, the Launcher's settings and the shelf's order |
| `/data/profiles/<id>/apps/<app-id>/` | The app's own files (`GIZLET_SAVE_DIR`) |
| `/data/profiles/<id>/services/<service-id>/` | The service's state (`GIZLET_STATE_DIR`) |
| `/data/profiles/<id>/enabled-services` | The services the profile starts at boot, one ID a line |
| `/data/profiles/<id>/home/` | The profile's home folder, mounted at `/home` |

At boot `gizlet-mount-data` mounts the profile named in `boot-profile` at `/run/gizlet/profile`, its `home/` at `/home`, and writes its ID to `/run/gizlet/profile.id`. Without a valid `boot-profile` it takes the oldest profile, and on a fresh card it creates the first one, called Default until it is renamed. Apps, services and the Launcher reach the current profile only through these paths.

Open **Settings → Profiles** to create, rename, switch and delete profiles, with the on-screen keyboard for names of 1 to 24 characters. A switch first stops every running service of the current profile and waits until each has exited, so its state is written back to that profile. It then names the new profile in `boot-profile` and restarts the handheld, which mounts the new profile and starts only the services it enables. Deleting a profile removes its whole folder after a confirmation. The current profile, and the one the next boot mounts, cannot be deleted. On a computer, profiles live under the launcher's data folder and a switch takes effect at once.

### Kids mode

A child profile runs in kids mode, so a child can play on their own while a parent chooses which apps run. [Parental controls](crates/base/src/parental.rs)

1. Open **Settings → Profiles** and choose a profile, including the current one. To create one first, choose **New Profile**.
2. Turn on **Parental Controls**. The first time, choose a device-wide parent PIN of 4 to 8 digits and confirm it. For subsequent profiles, enter the existing PIN.
3. Under **Allowed Apps**, turn on the apps this profile may use and choose **Done**. Each profile starts with an empty list. Apps installed later also need permission.
4. The current profile uses kids mode as soon as controls are enabled. Another profile uses it when selected. To change the list later, open the profile, choose **Manage Allowed Apps** and enter the PIN. Leaving the editor locks it.

Kids mode uses a green palette across the Launcher, a greeting and a shelf of allowed apps. **Brightness** and **Volume** show their level around the button. Press A, then Left and Right to change it, and A again when done. **Power** offers Sleep, Restart and Power Off. **Profiles** opens the profile list. Selecting any other profile, including another child profile, asks for the parent PIN before stopping services or changing the next boot. Cancelling or entering an incorrect PIN keeps the current profile active.

The Launcher, `gizlet run`, `gizlet start` and service settings check the current profile's allowed apps. The handheld returns to kids mode after an app exits, after sleep and at every boot until a parent switches profiles or turns off controls. After five wrong PINs, the next attempt waits 30 seconds. Further failures double the wait up to ten minutes. The Launcher and CLI share this retry limit across restarts.

The controls belong to the device, in `/data/device/settings/parental.ini`: the PIN as a salted SHA-256, never the PIN itself, and each child profile with its allowed app IDs. They apply only while a PIN is set. A parent who forgets the PIN can delete that file over ssh or from the recovery shell, which removes the PIN and every child profile's limits. The profiles and their data stay.

## Apps

Developers write `gizlet.toml` at the repository root. The store reads that file at the release tag, and the build generates `manifest.json` for each `.gzl`. The device reads the manifest from the package root, where `CHECKSUMS` lists the SHA-256 of every other file. The store also reads the manifest when it checks the package. [Gizlet format](https://github.com/gizlet/gizlet/blob/main/docs/gizlet-toml.md) · [Package reader](crates/packages/src/apps.rs)

The Launcher saves each Store app's category on the device. Opening the Store refreshes categories for previously installed apps during the update check. A sideloaded app can declare `category` in `manifest.json` as `game` or `app`. Learning apps, including older installations with `category = "learning"`, appear under Apps even offline.

```json
{
  "schema": 1,
  "id": "io.gizlet.overeaten",
  "name": "Overeaten",
  "names": { "zh-CN": "吃吃吃" },
  "version": "0.1.0",
  "runtime": 1,
  "target": "aarch64-unknown-linux-gnu",
  "tier": "lite",
  "entry": "bin/overeaten",
  "icon": "icon.png",
  "color": "#c8553d"
}
```

`id`, `name`, `version`, `tier`, `target` and `entry` are required. The app shelf uses the package's `icon`, `color` and localized `names` when provided. `description` and its `descriptions` translations are also optional. The OS supports runtime `1` and assumes it when omitted.

`schema` says how to read the manifest, and with it the package's kind:

| `schema` | `kind` | The OS treats it as |
| --- | --- | --- |
| `1`, or left out | Left out, or `app` | An app: every package built before schema 2 |
| `2` | `app` | An app, exactly like schema 1 |
| `2` | `service` | A background program that systemd runs. Its Launcher shortcut opens the service's controls. See [Services](#services) |

Any other schema, a schema 2 manifest without `kind`, and a schema 1 manifest whose `kind` is not `app` are refused. [Manifest contract](https://github.com/gizlet/gizlet/blob/main/docs/gizlet-toml.md#manifestjson)

Three optional fields concern what a package may do without root (see [Users and permissions](#users-and-permissions)). Every install checks them, from the Store, the inbox and `gizlet install`, and refuses a package that breaks a rule:

| Field | For | Rule |
| --- | --- | --- |
| `rootfs` | Apps | A SquashFS image in the package, by a relative path to a regular file, such as `"runtime.sqfs"` |
| `capabilities` | Services | Kernel capabilities from `CAP_NET_ADMIN`, `CAP_NET_BIND_SERVICE` and `CAP_NET_RAW`, each once |
| `permissions` | Apps | What the app may ask of the root side once a profile grants it, from `apps.read`, `apps.launch`, `status.read`, `system.open`, `device.control`, `fs.external`, `saves.manage`, `packages.manage`, `assets.scan` and `store.install`, each once. See [Permissions](#permissions) |

The installer accepts stored or deflated entries with canonical relative names. It rejects links, devices, setuid files, encryption and ZIP64, verifies every file against `CHECKSUMS`, and checks the reverse-DNS `id` and whether the device supports the package's `target` and `tier` (`aarch64-unknown-linux-gnu` or a static `-musl` program, and `lite` on the R36S). The package is unpacked beside the installed version and replaces it only when complete.

| Path | Holds |
| --- | --- |
| `/media/tf1/apps/<id>/` | The installed package, for every profile, on 4-partition cards |
| `/data/device/packages/apps/<id>/` | The installed package on 3-partition cards |
| `/run/gizlet/profile/apps/<id>/` | The app's own files in the current profile, kept across updates and uninstalls |
| `/run/gizlet/profile/launcher/recent.ini` | When each app last ran in the current profile, for the shelf's order |
| `/run/gizlet/profile/launcher/app-input.json` | Per-profile Layer 2 button remapping (`default` applies system-wide to Home, FN menu, confirm bar and apps; `apps.<id>` overrides while that app holds a foreground lease in `gizlet-inputd`), stacked on top of Layer 1 hardware calibration in `/data/device/settings/input-devices.json` |

An app runs with its folder as the working directory and `GIZLET_APP_ID`, `GIZLET_APP_DIR`, `GIZLET_SAVE_DIR` (its folder in the current profile), `GIZLET_SHARED_DIR` (its content shared between profiles), `GIZLET_LANG` (`zh-CN` or `en`, from the profile's language) and `GIZLET_SWAP_AB` (`1` or `0`; forced to `0` on Gizlet OS when `gizlet-inputd` is active so Layer 2 remapping is never double-applied). A dynamically linked entry runs through Gizlet runtime 1's `gizlet-run`, so it gets the runtime's glibc, raylib and Mesa; scripts and static executables run as they are.

### Users and permissions

On Gizlet OS no app or Store service runs as root. Root keeps the OS's own services, the Launcher, the Store's queue, the inbox, the AI gateway and the device's credentials. [Users](crates/base/src/users.rs) · [Owners and modes](crates/base/src/ownership.rs)

- **Private homes.** The Launcher and CLI keep root's settings in `/run/gizlet/root` (0700). The recovery shell uses it on newly flashed systems. Each app gets `HOME=$GIZLET_SAVE_DIR/.home` (0700) and XDG defaults there. Both `/home` and `/run/gizlet/profile/home` are mounted `ro,noexec,nosuid,nodev` for apps. A running app sees newly mounted cards under `/media`, and its own mounts stay in its namespace. File managers can request `fs.external` to manage files through the host proxy.
- **Upgrades.** For an existing save folder without `.home`, the first launch copies matching app files from `/home`, `.config`, `.local/share` and `.local/state`. For example, `dev.example.player` keeps `.playerrc`, `.config/player` and `.local/share/dev.example.player`. The old layout shared a single owner, so the [migration](crates/packages/src/apps/home.rs) matches the package ID, its last segment or the app's title. It checks organization folders used by SDL, Unity and Godot as well. It skips links, caches, unrelated files and global configuration. The originals remain in `/home`. Clearing saves disables future legacy imports for that app in this profile, so cleared progress stays cleared. Large saves migrate when space permits. Low space or a copy failure leaves the migration pending for a later launch. Migration, home copies and save exports keep 256 MiB free for system state.
- **TF2 access.** Ordinary apps can read the FAT32, exFAT and NTFS (`ntfs3`) card. The OS reserves group 19999 for the [desktop exchange directory](#desktop-storage). Its writable FAT32, exFAT and NTFS mounts use folders 0775 and files 0664 (dirty NTFS volumes fall back to read-only without group 19999). Ext4 cards retain their own owners and modes. Internal eMMC remains read-only. Apps keep their settings and saves in `GIZLET_SAVE_DIR` and share files through `GIZLET_SHARED_DIR`.
- **Devices only root opens.** `/dev/uinput`, which makes input devices, and `/dev/gizlet-osd`, the overlay the install confirmation shows on, are made root's and 0600 at boot and before every app starts, whatever the base's udev rules say. The controllers themselves stay writable to the `input` group: see [Confirming installs from apps](#confirming-installs-from-apps).
- **Root inside a user namespace.** An app that is root only in a user namespace of its own (`unshare --user --map-root-user`) is no root to `gizlet`, which still asks the broker.

- **Users.** Root-side `gizlet` gives every package ID a user of its own, from UID 20000 to 59999 with the GID the same, when it is installed or found installed. `/data/device/settings/uids.json` (root, 0600) records them; a UID is never reused and stays after an uninstall, so an app installed again finds its saves. Users are used by number: the read-only base cannot gain passwd entries by OTA, so `ps` and `ls -l` show numbers. The home user and group are 1000:1000, named `gizlet-home` on bases built since.
- **Apps.** `gizlet run` sets the app's supplementary groups (the home group and the base's `input`, `video`, `render` and `audio` groups, for controls, display, GPU and sound), its group and user, umask 077 and no new privileges before the entry starts, after creating its save folder (`0700`) and private `HOME` (`$GIZLET_SAVE_DIR/.home`, `0700`). Its `XDG_CACHE_HOME` is `/data/device/cache/apps/<id>`, its own; `PATH` starts with `/run/gizlet/bin`, this boot's CLI. A service's settings program runs the same way as the service's user. The drop is in the command line, `gizlet --drop-privileges UID GID GROUPS UMASK -- ENTRY`, which only root may run: an app starts in its systemd scope through `systemd-run`, which only root may call and which copies the command but nothing done before it runs. An app in the background keeps its user, and its `GIZLET_BROKER` (`/run/gizlet/broker/<hash>.sock`, the start of the ID's SHA-256, so the path fits a socket address whatever the ID's length) answers again once it comes forward.
- **Its own root filesystem.** For an app with `rootfs`, `gizlet run` loop-mounts the image (`ro,nodev,nosuid`) at `/run/gizlet-rootfs/<id>` before dropping root, sets `GIZLET_ROOTFS` to it, and unmounts it lazily when the app ends. Runs of the same app at once share the mount; the last to end unmounts it. An app sent to the background keeps it: a root process of its own (`gizlet --keep-rootfs ID PID`) holds the app's share until the app's process ends. The kernel lets unprivileged users make user namespaces, so the app builds its tree on it as its own user: `unshare --user --map-root-user --mount [--pid --fork]`, then `mount --rbind "$GIZLET_ROOTFS" root`, tmpfs on `root/tmp`, `root/run` and `root/dev`, binds of the `/dev` nodes, `/sys`, `/run/udev`, `/home`, `/media`, `/mnt` and its save folder, then `pivot_root` or `chroot`. Only root is mapped, so it cannot change user inside and does not need to. Where a fresh `proc` is refused, `mount --rbind /proc`; remounts keep the source's locked flags (`nosuid`, `nodev`, `noexec`).
- **`gizlet` from an app.** Apps call `gizlet` as before. The CLI, finding itself without root, hands the whole command line to the root `gizlet run` that started the app, over the socket in `GIZLET_BROKER`, with its standard input, output and error; it relays SIGTERM, SIGINT and SIGHUP and exits with the command's status. Root knows the app by the socket peer's UID, not by anything the app says, and runs only: `list`, `target`, `network site`, `network endpoint [--json]`, `input resolve`, `ai status`, `store search`, `store info`, `store updates`, `print printers`, `print jobs`, `print status`, `print discover`, `print default` and `print paper` without a value, `print submit` (a file is opened as the app and sent as standard input), `print cancel` of the app's own jobs, `run ID [ARGS]` (another app as its own user, kids mode's list applying; refused in read-only launcher preview mode, from service settings programs, and for service targets), and a settings program's `service start|stop|restart|status|logs|enable|disable` of its own service. `input resolve` and `target` also run as the app itself. Everything else is refused, naming the command, with status 77; without `GIZLET_BROKER` the CLI says to start the program from the Launcher.
- **Installs an app asks for.** `gizlet store install LINK [--dev]` and `gizlet store upgrade ID` from an app install or update Store apps only, are refused in kids mode, and need the person's answer first, on the overlay above the app or later in the Launcher; see [Confirming installs from apps](#confirming-installs-from-apps). [Broker](crates/session/src/broker.rs)

| Path | Owner and mode |
| --- | --- |
| `/data/device/`, `packages/`, `packages/apps/`, `packages/services/`, `runtime/`, `launcher-releases/`, `ota/`, `cache/`, `cache/apps/` | root, 0711 |
| `packages/apps/<id>/`, `packages/services/<id>/`, each Launcher release | root, folders 0755, files 0755 when executable and 0644 otherwise |
| `store/`, `settings/`, `inbox/`, `print/` | root, 0700 |
| `/data/profiles/`, `profiles/<p>/launcher/` | root, 0700 |
| `profiles/<p>/`, `profiles/<p>/apps/`, `profiles/<p>/services/` | root, 0711 |
| `profiles/<p>/apps/<id>/`, `profiles/<p>/services/<id>/`, `cache/apps/<id>/` | the package's user, 0700 |
| `profiles/<p>/home/` | 1000:1000, folders 0750, files 0640 (read-only and non-executable for apps) |

An app reaches the current profile only through `/run/gizlet/profile` and `/home`. Package IDs are public, so another app can name a save folder, but cannot enter it. Every app is in the home group (`1000`) so it can read `/home` and `/media/tf1`, and runs under umask 077 with its own private `HOME=$GIZLET_SAVE_DIR/.home`.

Every boot, before services and apps start, `gizlet service boot` makes it so: it gives a user to every installed package without one, and to every package whose saves or state a profile kept after an uninstall, then fixes what is wrong, for every profile, since a switch restarts into another. It walks with `lstat` and never follows a link, changes the owner of the entry itself, never enters another filesystem and leaves device nodes and hard-linked files alone. Everything under a profile's `apps/<id>/` and `services/<id>/` goes to that package's user, whatever its old owner: before this, RetroArch, PPSSPP and Browser wrote their saves as nobody (65534), other apps as root. `home/` goes to the home user and group. Package folders written 0700 by older installers and desktop apps become 0755. The Runtime (`/run/gizlet-ota-runtime`, `/data/device/runtime/1-current`, `/data/device/runtime/1`) is made reachable by every user, and `net.ipv4.ping_group_range` lets every group ping. A rollback to an older Launcher runs everything as root again and still works; the next boot of a newer one fixes what it made. `/data/device/info.json` says `"unprivileged": true`, so desktop apps say so before installing a service.

An app that plays for a long time without input can hold the device through gizlet-power's socket, `/run/gizlet/power.sock`. It connects and sends one request per line; the request holds until the next one or until the connection closes, so an app that exits or crashes gives the device back to its idle timer. Any user may connect.

| Request | Holds |
| --- | --- |
| `inhibit-sleep` | Allows dimming and screen-off on idle to save backlight power, while keeping CPU and network awake instead of entering deep sleep until released (plus a 60 s grace period). The power key and explicit Sleep still suspend immediately. Used for `systemd-logind` `sleep` inhibitors. |
| `awake` | No dimming and no idle sleep, with the screen on; the power key still sleeps the device. For video, read-along audio, and `systemd-logind` `idle` inhibitors. |
| `screen off` | No sleep, with the backlight off. Inputs still reach the app, and the power key does not sleep the device: gizlet-power sends the line `power` instead. For listening with the screen locked. |
| `screen on` | The backlight on again, still without sleep and still sending `power`, as when a locked screen lights up. Send `awake` to give the power key back. |
| `release` | Nothing: the idle timer runs again from now. |
| `sleep` | Nothing held; the device sleeps now, as the Power menu's Sleep does (root clients only; apps use `device.control` `power.sleep`). |

`gizlet-system-ui` watches `org.freedesktop.login1.Manager.BlockInhibited` on the system D-Bus so standard Linux `systemd-inhibit` locks apply automatically (`idle` holds `awake`; `sleep` alone holds `inhibit-sleep`). When `ssh.service` is turned on, its companion unit `gizlet-ssh-inhibit.service` (`gizlet system ssh-inhibit`) holds a standard `sleep` inhibitor while any remote SSH session is open, and releases it when the session ends (or after ~90 s on a dead peer via `ClientAliveInterval 30` / `ClientAliveCountMax 3`).

When the battery falls to 3 % on battery power, gizlet-power sends `battery-low` and ends every lease, so the device sleeps as usual. Unknown lines are ignored. [lease.h](../services/power/lease.h)

The launcher hands the screen to an app by writing its ID to `/run/gizlet-launch` and quitting. [start.sh](start.sh), the boot entry, hands its loop to `gizlet session`, which then runs the app and starts the launcher again when it exits, one program at a time (see [The session](#the-session)). On a computer the app opens beside the launcher.

Press B to go back one level in Launcher Settings. From the category list, B returns to the page that opened Settings. Press Home (the R36S's Fn key) to close a foreground program, including a service's separate settings program, and return to its caller. The Launcher restores the page, selection, and scroll position from before the handoff. When an app opens another with `gizlet run`, Fn ends the inner run first.

`gizlet run` sends the foreground app SIGTERM, then SIGKILL after three seconds if it is still running. Select and Start belong to the app. `gizlet run` listens for Home presses and also checks the device's held keys at least every 20 ms under normal scheduling. If an app exclusively grabs a device, a tap shorter than the polling interval may be missed. If Home is down when the app starts, release it before pressing again. Apps that keep progress should save it on SIGTERM. [Exit](crates/session/src/supervise.rs)

While neither holds the display, the LCD shows the kernel's text console. start.sh clears it and hides its cursor, and the kernel prints no messages there. On devices with a full-screen `/dev/gizlet-osd` overlay (such as RK3326, RK3566 and H700), the system UI service covers app launches on that overlay before the Launcher closes DRM—showing the app's icon with a liquid light border and a playable bouncing `g_` proton mini-game (`A`/`Up` to jump)—and punches an alpha wave cutout once the new app flips its first real DRM frame (or resumes from background); devices without a full-screen overlay show black until the app draws its first frame. At boot the boot splash holds the LCD instead: the Launcher connects to `/run/gizlet-splash.sock` as it starts, sends `finish` right before it opens the display, waits up to 800 ms for the splash to end into black, and fades Home in from black over 220 ms. [Handoff](crates/session/src/splash.rs)

On Gizlet OS, `/usr/bin/gizlet` runs the CLI from the Launcher release selected at boot. Apps and services' settings programs run without root, and their `gizlet` asks root for what they may do (see [Users and permissions](#users-and-permissions)). On a computer, run `cargo run --release --bin gizlet-cli -- COMMAND` from `launcher/`. Set `GIZLET_PREFIX` to choose the data root that holds `device/` and `profiles/`; it is `/data` on Gizlet OS. [Commands](crates/cli/src/lib.rs)

| Command | Does |
| --- | --- |
| `gizlet install FILE.gzl` | Installs or updates an app, refused while that app runs; or a service (see [Services](#services)) |
| `gizlet uninstall ID` | Removes an app, refused while it runs, or stops and removes a service. Every profile keeps its data of it, for when it is installed again |
| `gizlet list` | Lists installed apps: ID, version and name |
| `gizlet run ID [ARGS]` | Runs it here and waits; the screen must be free, as in the recovery shell |
| `gizlet start ID` | Asks the launcher on the screen to quit and run it, then come back |
| `gizlet run --launcher-mode\|--preview ID` | Runs an app as the profile's [home launcher](#custom-launchers), or tries it out with only its read permissions; root only, as `gizlet session` and the built-in Launcher do |
| `gizlet session --launcher PATH` | Runs the screen's programs in turn from boot: the built-in Launcher at `PATH`, the profile's launcher and the apps they start. [start.sh](start.sh) runs it |
| `gizlet host COMMAND [--json]` | From an app: asks what its profile granted it, as [the host proxy](#the-host-proxy) does. `gizlet host` alone lists the commands; `gizlet host mock` serves the proxy on a computer |
| `gizlet target` | Prints the target triple and tier packages must match |
| `gizlet network site` | Prints the device's effective official Gizlet HTTPS origin |
| `gizlet network endpoint [--json]` | Prints the device's cached STUN public endpoint (`ip:port` or JSON) |
| `gizlet input resolve [--json \| --sh]` | Prints the effective Gizlet input mapping resolved from `GIZLET_INPUT_CONFIG` and `GIZLET_SWAP_AB` as JSON (default) or POSIX shell `KEY=VALUE` lines |
| `gizlet ai status` | Shows whether apps may use AI and the account they use |
| `gizlet ai enable`, `gizlet ai disable` | Lets every app use AI through `http://127.0.0.1:8766/v1`, or not |
| `gizlet ai serve` | Runs the AI gateway; `gizlet-ai.service` runs it at boot |
| `gizlet store search [WORDS]` | Searches the Gizlet Store for listed apps this device runs |
| `gizlet store info LINK` | Shows an app's page from a short link (`rocket`, `gizlet.io/rocket`), a GitHub repository or a hosted gizlet (`gizlet.io/idy/rocket-snail`), listed or not |
| `gizlet store install LINK [--dev]` | Installs an app or a service from its short link, GitHub repository or hosted gizlet's key, listed or not: its stable release, or with `--dev` its development releases too. A gizlet with only development releases follows dev anyway |
| `gizlet store channel ID [stable\|dev]` | Shows or sets the [update channel](#update-channels) the Store follows for an installed gizlet, for every profile, and checks it at once |
| `gizlet store updates` | Lists updates for the apps and services installed from the Store, each on its own channel; one back to an older stable release says so |
| `gizlet store upgrade [ID...]` | Installs those updates, all of them without IDs |
| `gizlet store like\|unlike LINK` | Likes or unlikes a gizlet as the signed-in Gizlet account |
| `gizlet store likes` | Lists the gizlets liked by the signed-in Gizlet account |
| `gizlet store rate LINK 1..5`, `gizlet store unrate LINK` | Sets, updates, or clears your 1–5 star rating for a gizlet |
| `gizlet store comments LINK [--cursor C] [--json]` | Reads a gizlet's public comments and replies (works signed out) |
| `gizlet store comment LINK [--reply ID] TEXT` | Posts a comment or reply (up to 500 characters) as the signed-in account |
| `gizlet store delete-comment ID` | Deletes one of your own comments or replies |
| `gizlet service list` | Lists installed services: ID, version, state, `enabled` or `disabled` at boot, and name |
| `gizlet service status ID` | Shows a service's state and process, whether it starts at boot, its unit and its folders |
| `gizlet service start\|stop\|restart ID` | Starts or stops a service now; stopping ends every process it started |
| `gizlet service enable\|disable ID` | Chooses whether a service starts at boot, without starting or stopping it |
| `gizlet service logs ID [-f]` | Shows a service's output from the journal, or follows it |
| `gizlet profile list` | Lists the profiles: ID, name, and `current` or `next boot` |
| `gizlet profile current` | Shows the current profile's ID and name |
| `gizlet profile create NAME` | Creates an empty profile |
| `gizlet profile rename PROFILE NAME` | Renames a profile, given by its ID or name |
| `gizlet profile switch PROFILE [--pin-stdin]` | Stops the current profile's services, then restarts into PROFILE. To leave a controlled profile at the command line, supply the parent PIN from a pipe using `--pin-stdin`. |
| `gizlet profile delete PROFILE --yes` | Deletes a profile other than the current one, with all its data; without `--yes` it says what would be deleted |
| `gizlet system reload-runtime FILE.sqfs` | Activates a local runtime 1 image for new launches on Gizlet OS as root |
| `gizlet inbox apply` | Makes the changes a computer left in `/data/device/inbox`, then writes `/data/device/info.json`; `gizlet-inbox.service` runs it at every boot. See [Changes from a computer](#changes-from-a-computer) |
| `gizlet inbox status` | Shows the changes waiting there, whether they are being made, and how each change of the latest plan ended |
| `gizlet print ...` | Adds printers, prints PDFs and follows or cancels jobs. See [Printing](#printing) |
| `gizlet remote` | Shows [Remote Connection](#remote-connection)'s Wi-Fi Access: the switch, the account, the LAN key, whether its service runs, its addresses, and the computers and browsers connected |
| `gizlet remote on\|off` | Turns Wi-Fi Access on or off for the whole device; on needs the device signed in. A running Launcher follows the change |
| `gizlet remote browsers on\|off` | Turns Browser Access on or off: whether browsers may sign in too, over plain HTTP |
| `gizlet remote disconnect ID` | Ends a connected computer's or browser's session; `gizlet remote` lists their IDs |
| `gizlet remote serve` | Runs the service here; `gizlet-remote.service` runs it on Gizlet OS |
| `gizlet diag [--json \| save]` | Prints the full redacted hardware, boot, and sleep/wakeup diagnostics report (plain text or JSON), or overwrites the latest snapshot at `/data/device/diagnostics/hw-report-latest.txt` and `GIZLETBOOT/diagnostics/hw-report.txt` |
| `gizlet test [auto\|manual]` | Starts the on-device Launcher compatibility flow (`auto` by default). It persists every page and setting step under `device/diagnostics/compat-test/`, and the card log is mirrored to `GIZLETBOOT/diagnostics/compatibility-test.log`. Use `--status --json` to inspect it or `--cancel` to stop it. |
| `gizlet diag video [--json]` | Shows V4L2 nodes and drivers, Runtime 1 decoders, a 1080p H.264 decode test, SDL2 video drivers, DRM connectors, OpenGL ES rendering and Vulkan devices. |

### Video diagnostics

Run `gizlet diag video` over SSH while the Launcher is on screen. It uses the active Runtime 1 without taking over the display, playing sound, reading personal videos or downloading anything. The regular `gizlet diag` and `gizlet diag save` skip these probes.

The `H.264 1920x1080` line names the decoder that produced a frame. For example, `hardware via v4l2slh264dec` means the VPU decoded the built-in sample. `software via avdec_h264` means FFmpeg decoded it on the CPU. The command tries registered V4L2 H.264 decoders first and lists any failed attempts before a software fallback. A missing probe usually means the active Runtime predates this command. Update the OS runtime and try again.

For scripts, `gizlet diag video --json` reports the result in `media.h264_1080p.path` (`hardware`, `software`, `failed` or `unavailable`), with `decoder`, `format` and `attempts` alongside it. A completed report exits successfully even if an individual probe fails. One frame tests decoding only. SDL2 lists compiled drivers, GLES renders offscreen, and Vulkan lists devices including CPU implementations. The times include process startup.

An app may bundle its own mpv and FFmpeg. The report lists `--hwdec=help` and `--vo=help` from a system mpv if present. It never starts binaries from app packages. To check an app's player, use that build in its usual environment with `--term-playing-msg='hwdec=${hwdec-current} vo=${current-vo} context=${current-gpu-context}'` while playing a local video.

See [Activating a new build](../runtime/README.md#activating-a-new-build) for runtime updates.

### Desktop storage

The OS starts a mount worker for any app declaring `desktop_session = "guarded"` or `desktop_session = "container"` (see [Linux desktop sessions](DESKTOP.md)). On a four-partition card, the desktop can always exchange files with a computer in its own `GIZLET_SHARED_DIR`. Everyone using that app on the device shares these files. Private configuration belongs in `GIZLET_SAVE_DIR/.home` on ext4.

| Desktop location | Access |
| --- | --- |
| `/media/shared` | This app's cross-profile directory, writable. The desktop binds `GIZLET_SHARED_DIR` here. |
| `/media/home` | Current profile's public home, read-only. |
| `/media/tf1` | Public exFAT, read-only, with the `apps` and `shared` trees masked. |
| `/media/tf2` | The card identified by the board's TF2 rule, read-only even with a custom host mount name. |
| `/media/exchange-tf2` | Writable only with `fs.external` and an existing `Gizlet` directory at the root of a writable FAT32, exFAT or NTFS TF2 card. Create that folder on a computer before inserting the card. |
| `/media/usb-sda1` and similar | Each host-managed USB filesystem, read-only. Eject applies to every partition of the same disk. |

Select **Permissions** on the app's details page to grant or revoke `fs.external` for the current profile. The Launcher applies that choice at each launch. Kids mode and launcher previews expose only the app's own shared directory in this view. Without a grant, an ordinary desktop session (or guarded desktop launcher) can browse the public volumes. With a grant, the host proxy offers volume discovery and eject to the desktop session. Use the exchange directory for writes. Generic file operations through the privileged proxy stay disabled for desktop sessions.

The desktop recursively binds `GIZLET_DESKTOP_MEDIA` (`/run/gizlet/desktop-media`) into its own `/media` and keeps the mount a recursive slave. Every intermediate namespace must preserve incoming propagation. The child drops all copies of the host's raw `/media` mounts before receiving the exchange group. It retains the app package and shared directory at the paths the Launcher supplied. The host prepares each external bind with `nodev,nosuid,noexec,nosymfollow` and its final write policy before publication. No device nodes or host mount privileges are provided. The application can refresh from its own mount table on changes. The base image must provide the board helpers for TF2 exchange and the USB storage drivers and service for USB access. An OTA Launcher update alone cannot add those components.

Close files and terminals using the drive, then choose **Eject**. Wait for confirmation before removing it or switching the USB port out of Host mode. A busy drive, an asset scan or a changed attachment can block eject. Refresh and retry. After an unexpected removal, close stale files and check for unsaved changes.

## Store

Each native Store package can be up to 2 GiB, including each runtime dependency. Older launchers reject packages larger than 1 GiB. Update the OS first when installing a larger title.

The Store installs from [gizlet.io](https://gizlet.io) without an account. Metadata and artwork use one pooled HTTP client. Package downloads use `curl`. Its lists and search show compatible apps and services. A short link ID (`rocket`, `gizlet.io/rocket`), a GitHub repository or a hosted gizlet's key also lets you install an unlisted app or service.

A gizlet's key is its GitHub repository, `github.com/<owner>/<repo>`, or for a hosted gizlet, which its developer publishes by uploading packages to gizlet.io rather than through GitHub Releases, `gizlet.io/<owner>/<slug>` (an account's handle and a lower-case slug). The key names the gizlet, not a site: on a mirror the device asks the mirror's API about `gizlet.io/...` too. The lists and search ask for `hosted=1`, since gizlet.io leaves hosted gizlets out of the lists of launchers that cannot install them, and the gizlet's details show its owner and name for either kind. A package downloads into `/data/device/store/downloads`, resumes after a dropped connection, must match the size and SHA-256 the API named, and installs like `gizlet install`. Updates are only ever installed when asked for. [Store](crates/packages/src/store.rs)

Signing in to gizlet.io, which the Store's Fame, likes, ratings and comments use, is under [Gizlet Account](#gizlet-account).

**Likes, ratings and comments.** On a gizlet's Store page, the facts strip below the action buttons groups three interactive cells on the left (**Like**, **Rate**, and **Comments**) beside read-only **Fame** and **Size**. Signed-in users can toggle likes inline, pick or clear a 1–5 star rating in a bottom sheet, and open the dedicated **Comments** page (also reachable from the two-comment preview card between About and Developer) to read threaded discussions, expand long reply chains, post new comments (`Y` or the compose row), reply to any comment or reply (`A`), and delete their own (`X`). Browsing comments works signed out; activating Like, Rate, Write Comment or Reply while signed out prompts to jump to **Settings → Gizlet Account**. Unpublished or blocked gizlets disable these controls. The same actions are available over SSH via `gizlet store like|unlike|likes|rate|unrate|comments|comment|delete-comment`, and stay outside the app broker allowlist so apps cannot interact on a user's behalf. [Community UI](src/ui/store_community.rs) · [Community API](crates/packages/src/store/community.rs)

**Settings → Store** shows queued and active Store downloads. Select a task to cancel it before installation starts. Below them it lists the changes from a computer, each with how it ended (see [Changes from a computer](#changes-from-a-computer)). On Gizlet OS an on-demand systemd service runs the queue. You can open an installed game during a download and see the remaining jobs and results when you return to the Launcher. The queue lives for the current boot. The package manager refuses to replace a game while it is running.

Each app or service installed from the Store is recorded in `/data/device/store/origins.json` with its key and GitHub's id for the repository (Gizlet's, from 10<sup>12</sup> up, for a hosted gizlet); update checks send both unchanged. The record only says where the installed copy came from, so updates and the channel know which Store entry to ask. Installing a package whose ID is already installed replaces it, whether it came from the same repository, another one, a new repository at a renamed one's path or a file: every profile keeps its saves and data of it, and the install overwrites the record. Only the kind must match, as an app never replaces a service with its ID or the reverse. The Store page of a gizlet whose ID is installed from elsewhere offers **Install**, which replaces that copy, and its **Update channel** button chooses what Install installs, as before installing. An update is installed only while the copy it was found for is still the one installed: once another repository's package or a file has replaced it, the update is dropped and the next check asks about the new copy. Installing a file with `gizlet install` or uninstalling forgets the record. Store installs, updates and removals take `/data/device/store/.lock`, so two commands at once take turns. Store art is cached as PNGs in `/data/device/store/cache`, the least recently used first out beyond 32 MiB. `GIZLET_MIRROR` overrides the site origin for all first-party requests during development and testing (see [Gizlet Site](#gizlet-site)).

The Store opens on Featured. A single `GET /api/v1/store/home` request returns the first 24 curated cards, up to 50 separately marked carousel slides and platform counts. If more slides are available, the grid is usable while the rest load. Left and Right move through the slides. Press Y for sections, X for filters or search in All, and A for details. All uses a text-only list with local search. Downloads, Newest and Updated have their own sort orders.

The Launcher asks for the native target and, on GNU/Linux, the same CPU's static musl target in `compat`. The server ranks their union before pagination. Browse pages, search results and filtered lists keep the server order and follow one `next_cursor` through `GET /api/v1/gizlets?view=launcher`. On older sites without a home endpoint, the Launcher fetches the shelves separately. Only servers without `compat` support need separate requests and local merging for each target. Cached first pages and the last complete carousel are available offline. The cache is scoped to the site, targets and tier.

The Store asks for confirmation before installing a service because it starts now and at every boot; the confirmation lists the kernel capabilities it declares. While a gizlet downloads or installs, its card shows progress. On its page, press A on the stop button to cancel a queued or active download before installation starts. Without a network, the Store shows the last saved lists. [Store pages](src/ui/store.rs) · [Store state](src/storefront.rs)

**Needs update.** Gizlet OS runs apps and services as their own users, not as root. gizlet.io's update check (`POST /api/v1/updates`) names `min_unprivileged` for each gizlet whose older releases needed root: the lowest version that runs without it. The Launcher keeps those minimums in `/data/device/store/unprivileged.json` until the next check, so they apply offline and after a restart. A Store gizlet installed below its minimum, compared as `compareVersions` does (see [Update channels](#update-channels)), has a red **Needs update** badge on its tile on Home, in Games, Apps and Services, and on its installed Store card; its details say which version it needs. A copy from a file or from another repository is not the Store's to update and has no badge. The first time Home shows in a boot with any of them, a banner beside the favorites lists them; Up reaches it, A (**Update All**) queues their updates as the Updates tab does and says which have no new version yet, and B puts it away. Either way it does not come back until the next boot (`/run/gizlet/launcher/needs-update-shown`). The Launcher checks for updates once a boot as soon as it is online, so the badges and banner are current. `gizlet store updates` prints the same on standard error. Kids mode has no Store and shows none of this. With `GIZLET_FAKE_DEVICES=1`, the simulated Clock Sync service needs an update. [Store](crates/packages/src/store.rs) · [Home](src/ui/home.rs)

### Update channels

Each gizlet from the Store follows one of two channels, for the whole device and every profile: **Stable**, its stable releases, or **Dev**, its development releases too. A development release has a prerelease part in its version, such as `0.2.3-dev.41`; gizlet.io's CI publishes one on every merge to a gizlet's main branch. The channel is recorded on the gizlet's entry in `/data/device/store/origins.json` as `"channel": "stable"` or `"dev"`; an entry without one, as written before channels, follows stable. Launchers from before channels ignore the field and update from stable.

- A new install follows stable. A gizlet that has no stable release yet says **Dev only** on its Store page, its button installs the development release, and it follows dev.
- Press `A` on a gizlet for its details and choose its channel under **Update channel**. On its Store page, the **Update channel** button does the same, and before it is installed, chooses what **Install** installs.
- Switching checks that gizlet's updates at once. A different version shows as **Update to** that version in its details and in the Store's Updates tab. Back on stable after a development release, the stable release may be older: that update says **Back to Stable**, and installing it replaces the development release, keeping every profile's saves. Without a stable release yet, the installed development release stays.
- A gizlet that follows dev has a **DEV** badge at the top left of its tile on Home, in Games, Apps and Services, and on its installed Store card. Store cards of gizlets with only development releases say **Dev** there.
- The Store's lists and search ask for `channel=dev`, so gizlets with only development releases appear. Installs ask for the gizlet's channel; update checks name each gizlet's channel, and gizlet.io answers with `downgrade` for an older stable release. Gizlet versions compare as the Store's `compareVersions` does: any number of numeric parts, then a release above its prereleases.

From a shell, `gizlet store channel ID` shows the channel, `gizlet store channel ID stable|dev` sets it and checks for an update, and `gizlet store updates` and `gizlet store upgrade` follow each gizlet's own channel. `gizlet store install LINK --dev` installs a development release. [Store](crates/packages/src/store.rs)

### Confirming installs from apps

An app can ask for a Store app to be installed or updated: `gizlet store install LINK [--dev]` or `gizlet store upgrade ID`, run as the app, reaches the root side of `gizlet run`, which installs nothing until the person holding the handheld agrees. Only Store apps are installed this way, never services or files, and kids mode refuses every request. [Confirmation](crates/session/src/confirm.rs)

**Why a sequence, not just A.** Apps run in the `input` group, and the evdev nodes stay as Debian makes them, 0660 root:input: flutter-pi opens them through libinput with `O_RDWR`, as other SDL and udev input code may, so taking write access away would leave Gizlet Live and every flutter_gizlet app without controls. An app can therefore write presses into a controller, and a grab does not stop that. What it cannot do is see the overlay or the Launcher's screen. So each request shows three D-pad directions drawn for it alone from the kernel's CSPRNG (`getrandom`), such as 「依次按 ↑ ← ↓，再按 A 安装 · B 取消」 or "Press ↑ ← ↓, then A to install · B to cancel". Only those directions in order, then A, install. B, or Home, cancels. Any other press, a wrong direction or an A too early included, declines, and the app that asked may not ask to install anything again until the next boot: its ID is kept in `/run/gizlet/confirm-locked/` (root, 0700), and its `gizlet store install` or `store upgrade` fails at once saying so. A guess is right one time in 64 and costs the app every later request this boot. A plain B carries no penalty. A held direction counts once, not as it repeats.

- **Above the app.** Where the kernel has `/dev/gizlet-osd`, a bar on that overlay (at most 448×128, centered at the top of the screen, drawn on the CPU in Gizlet Sans in the profile's language) shows who asks, what, its version and size, with **A Install** and **B Cancel**, and across its bottom the sequence to press. The buttons are read from evdev through gizlet-device-input's mapping, with Swap A/B applied, and the gamepads are grabbed while the bar shows when they can be, so the app does not see the person's presses. Home cancels too, and as always it also ends the app. A press counts only once the button has been seen up after the bar appeared. The bar waits for an answer and then hides; an accepted install goes to the Store's queue like one started from the Store page. The overlay has one owner at a time: the volume capsule opens it only while it shows, so a bar waits up to three seconds for it.
- **Back in the Launcher.** Without `/dev/gizlet-osd` (A133/A133P, older kernels, QEMU), CLI requests (`gizlet store install` / `upgrade`) are written to `/run/gizlet/confirm/<n>.json` (root, 0700 folder, 0600 file) and exit with status 75, waiting for the Launcher. Host proxy `store.install` requests write the full resolved batch (`items[]`) to `/run/gizlet/confirm/<n>.json`, push a temporary `--open confirm` handoff onto `/run/gizlet-handoff.json` (`return_stack` preserves any outer custom launcher), broadcast `session.handoff`, and reply `{accepted: false, deferred: true, handoff: "exit_to_system", ...}` so the app exits immediately into the built-in Launcher's confirmation dialog and returns cleanly once confirmed or cancelled. The same app asking again for the same target set replaces its request. When the Launcher is on screen it shows each waiting request, oldest first, as a dialog with a sequence of its own: the sequence, then A, queues the install(s) through `gizlet-store-jobs`, and B cancels. A request is deleted once answered and queued, refused or failed; a request that cannot be read is deleted, and the folder empties at every boot.

## Custom launchers

An app can be a profile's home screen in place of the built-in one: a launcher of its own design that lists the apps, shows the device's status and opens games and system pages. It gets each of those through a permission the person grants it, profile by profile, and asks for them over a socket of its own; the built-in Launcher stays underneath for updates, settings and recovery. [Permissions](crates/packages/src/permissions.rs) · [Session](crates/session/src/handoff.rs) · [Host proxy](crates/session/src/host_broker/mod.rs) · [In the built-in Launcher](src/app/launcher.rs)

### Permissions

An app lists what it will ask for as `permissions` in `gizlet.toml`, which its build copies into `manifest.json`. Only apps declare them, each once, from:

| Permission | Lets the app |
| --- | --- |
| `apps.read` | List the installed apps (and services), with their icons, colours, last play and whether an update waits; hear how the last app it started ended |
| `apps.launch` | Hand the screen to another installed app, or bring back the one playing in the background |
| `status.read` | Read the battery, network, Bluetooth, volume, brightness, what plays and the Store's downloads, and hear when they change |
| `system.open` | Hand the screen to a page of the built-in Launcher: its home, Settings or one of its categories, the Store, profiles, power |
| `device.control` | Set the volume, mute and brightness, control what plays and its volume, cancel a download, put the device to sleep |
| `fs.external` | List, inspect, create folders, copy, move and delete files in the profile home (`/home`), on the TF1 exFAT partition (`/media/tf1`) and on TF2. TF1's `apps/` and `shared/` trees are protected against changes. USB storage is read-only. |
| `saves.manage` | Back up an app's saves in the current profile as a zip in `/home`, restore one, clear them |
| `packages.manage` | See storage use, install a `.gzl` from `/home` or the TF2 card, uninstall apps |
| `assets.scan` | List mounted storage volumes and their L1 file-index state, refresh L1 `VolumeFileIndex`, and run stateless in-memory rule matching against a read-only `rules_path` inside the caller's package without mutating `asset-rules.json`, `asset-index.json` or `asset-bindings.json` |
| `store.install` | Request single or batch app installs from the Gizlet Store through `store_jobs` after one confirmation prompt on the hardware overlay or built-in Launcher fallback (never installs `runtime` or `service` packages directly) |

Installing grants nothing. Each profile keeps what its person turned on, app by app, in `launcher/permissions.json` (root, 0600), so one profile's choices never reach another: press `A` on the app for its details, where **Permissions** lists each with a switch. An update keeps what was granted for the permissions it still declares; one it adds starts off, and its details say the new version asks for more. Uninstalling forgets the app in every profile. In kids mode `fs.external`, `saves.manage`, `packages.manage`, `assets.scan` and `store.install` are never given, and neither are controls of what plays and downloads. The Store's page of an app lists what it declares before it is installed.

What the app gets when `gizlet run` starts it is what it declares and its profile granted. Restoring or clearing saves, installing and uninstalling also wait for the person's answer on the [confirmation bar](#confirming-installs-from-apps), with a sequence of its own, and a wrong answer locks the app out of them until the next boot.

### Choosing a launcher

An app that declares `apps.read` or `apps.launch` can be a launcher. Its details have **Set as home launcher** and **Try it (read-only)**; **Settings → Profiles**, on a profile, has **Home launcher**, where a parent picks one for a kids profile too (it joins the kid's allowed apps), or **System home** for none. The setting is `launcher = ID` in the profile's `launcher/settings.ini`. Choosing an app for the first time turns on what it declares but files, saves and packages, which the person turns on under **Launcher permissions** when they want them. Trying one out runs it with only the `apps.read` and `status.read` it declares, whatever was granted, and ends back in the built-in Launcher.

In **Store → Platforms**, the **Launchers** (启动器) card follows Gizlet and Services. It lists curated home screens using `kind=app&category=app&tag=launcher&awesome=1` and shows the count from `platform_awesome_counts.launcher`. The **X** filter is unavailable inside this card because adding another tag would widen the search.

**My Pocket → Platforms** shows the card as soon as one launcher is installed, even if it is the only app. [Card selection](src/assets.rs) uses the `launcher` tag (including the legacy aliases `launchers` and `home-screen`) from the Store record in `origins.json`. When that field is absent, it uses the package manifest's optional `tags`. Each launcher appears on just one platform card. Permissions still determine which apps a profile can choose as its home screen.

The launcher takes the screen once the person is back on the built-in home, and from then on directly at every boot (without spawning the built-in Launcher or showing an app-launch loading screen). As the profile's Home at the bottom of the session stack, the FN system menu hides **Continue** and **Quit** (and boards without an OSD ignore physical FN presses), matching the built-in Home across both adult and kids profiles. Holding SELECT for a second as the handheld starts keeps the system home for that boot instead—use that (or the launcher's own `system.open` entry, if it provides one) to update, uninstall, or change the launcher, since the package manager does not replace a package while it runs. The dock's first button, **Open** *launcher*, goes back to it after holding SELECT.

### The session

[start.sh](start.sh) hands the screen to `gizlet session` (root), which runs one program at a time with the whole device: the built-in Launcher, the profile's launcher (`gizlet run --launcher-mode ID`) and the apps either one starts. Nothing nests: a launcher that opens a game ends first, so the game has all the memory, the display and the sound card, and the session starts the launcher again after the game ends or goes to the [background](#background-audio).

- On an ordinary boot with a profile default launcher (not first-boot welcome, not an unconfirmed OTA trial, no pending G31 driver probe, no pending inbox updates for that launcher, and SELECT not held), `gizlet session` starts `gizlet run --launcher-mode ID` directly without spawning the built-in Launcher: the boot splash stays on screen through mounts and broker setup and finishes right before the custom launcher executes, with no app-launch loading overlay. When returning from an app or system page, the profile launcher likewise starts directly without an app-launch loading overlay.
- What runs next is written to `/run/gizlet-handoff.json` (root, 0600): `next` (an app with its arguments, a launcher, or a system page), `return_to`, `return_stack` (outer callers preserved across nested app handoffs), optional `unwind_apps` (clear all app layers straight to home), and the `return_context` the caller hears next: `reason` (`app_exit` or `app_background`), `app_id`, `duration_secs`, `exit_code` and `backgrounded`.
- Ordinary apps (`Mode::App`) calling `apps.launch`, `apps.resume`, or a non-`home` `system.open` push themselves (including launch arguments) onto the return stack by default (`"return": true`), or pass `"return": false` (`--no-return`) to replace their own layer without pushing. When a child app exits, the caller resumes with `return_context` in `hello` (when granted `apps.read` or `apps.launch`). While an ordinary app sits on the return stack, the FN menu's **Quit** pops only the top layer (returning to the caller) and **Return to Home** clears every app layer straight back to the profile's home screen (as do **Go Home and Keep Playing**, download switching, and shutdown). Cycles collapse automatically (restoring `Target::Launcher` mode if the bottom launcher is hit), the app return stack is capped at 8 frames (never evicting a bottom custom launcher), rapid bounce loops (`≤ 2 s` for 6 consecutive hops) auto-unwind home, holding SELECT for a second unwinds straight to home, and guarded desktop failures inside an ordinary app stay on the built-in home so the host recovery notice remains visible.
- A page a launcher opens with `system.open` comes back to the launcher when the person leaves it with B: the page's category list, the Store's page, the profile list, or the power dialog closed. `system.open("home")` stays on the built-in home.
- A profile launcher running in `--launcher-mode` (`Mode::Launcher`) is the bottom of the session stack and cannot be quit via FN (its FN menu hides **Continue** and **Quit**, and non-OSD supervisors ignore physical FN presses); trying a launcher out with `--preview` (`Mode::Preview`) sits on top of the built-in Launcher so FN **Quit** returns cleanly to its detail page. A launcher that voluntarily exits with status 0 on its own, or SELECT held for a second as the launcher is about to start (as the handheld starts, again after it failed, or back from an app it opened), leaves the built-in home on screen until the person goes back (`/run/gizlet-stay-home`). `gizlet session` looks for SELECT before direct boot, and `gizlet run --launcher-mode` before starting the launcher. SELECT is wherever the input mapping puts it, on any gamepad but the virtual ones apps make, and a second is longer than a game's SELECT+START quit holds it ([hold_select.rs](crates/session/src/hold_select.rs)).
- A launcher that fails (exits with any other status) is started again a second later, for as long as it fails. Nothing is counted: holding SELECT is the way out of a launcher that keeps failing, or that takes the handheld down as it starts.
- On Gizlet OS, core interactive services (`gizlet-session.service`, `gizlet-system-ui.service`, `gizlet-inputd.service`, `gizlet-power.service`) run with `OOMScoreAdjust=-500` (and `gizlet-session.service` sets `OOMPolicy=continue` so a child Launcher OOM kill does not tear down the session supervisors), while `gizlet run` resets every supervised app, custom launcher, and desktop session back to `0` at spawn so OOM reclamation targets apps first (and stops any orphaned non-background `gizlet-app-<id>.scope` if an app or supervisor dies by signal). When a display is present and no unconfirmed OTA trial is active, `gizlet session` automatically cleans up stale PID/DRM/overlay state and restarts a crashed built-in Launcher with bounded backoff (`1s`, `1s`, `2s`, `2s`; counter resets after 15 s of healthy uptime), handing off to `boot-session`'s local recovery shell after 5 consecutive rapid crashes; `boot-session` similarly applies a bounded outer retry (up to 2 restarts, preserving `/run/gizlet-session.prev.log`) if `gizlet session` itself exits abnormally without a custom `boot.ini`.
- While the launcher has the screen (`/run/gizlet-launcher-active` holds its ID and PID), `gizlet start ID`, Remote Connection and the FN menu's **Open** ask it for the app: it hears `session.handoff`, and is ended 1.5 seconds later if it has not quit.

### The host proxy

When `gizlet run` starts an app that gets a permission, or a launcher, it listens on a Unix socket of the app's own, `/run/gizlet/host/<hash>.sock` (0600, the app's user's; the hash is the ID's SHA-256 prefix, with `-<pid>` added while another run of the app listens), and names it in `GIZLET_HOST_SOCK`. Every connection's peer must be the app's user (`SO_PEERCRED`). It speaks JSON lines of at most 256 KiB:

```json
{"type":"hello","version":1,"mode":"launcher","kids_mode":false,"capabilities":["apps.read","apps.launch","status.read"],"profile":{"id":"default","name":"Idy","language":"zh-CN","theme":"dark","swap_ab":false,"clock_24h":true,"battery_percent":true,"ui_sounds":true},"return_context":{"reason":"app_exit","app_id":"io.gizlet.overeaten","duration_secs":1420,"exit_code":0,"backgrounded":false}}
{"id":1,"method":"apps.launch","params":{"id":"io.gizlet.overeaten","args":[]}}
{"id":1,"ok":true,"result":{"handoff":"exit_to_run"}}
{"id":2,"method":"fs.external.ls","params":{"volume":"tf2","path":"roms"}}
{"id":2,"ok":false,"error":{"code":"permission_denied","message":"permission fs.external is not granted","permission":"fs.external"}}
{"type":"event","event":"status.changed","data":{"battery":{"percent":82,"charging":false},"network":{"online":true,"kind":"wifi","signal":71,"usb_sharing":false},"bluetooth":{"connected":0},"audio":{"volume":45,"muted":false,"output":"speaker"},"brightness":60}}
```

`mode` is `launcher`, `preview` (tried out) or `app`; `capabilities` is what the app may do now. Params are an object, and a key a method does not take is refused. In the status, `network.kind` is `wifi`, `ethernet`, `cellular`, `other`, or `usb` when the only internet comes over the cable from a computer, and `usb_sharing` says the computer gives the device its internet over the cable, through Gizlet Desktop's relay or an address its DHCP handed out; a plain cable to Gizlet Desktop is neither.

| Method | Permission | Params → result |
| --- | --- | --- |
| `hello` | — | The greeting again |
| `apps.list` | `apps.read` | `include_services`, `include_self` → `apps` with each app's `id`, `kind`, `name`, `localized_name`, `category`, `tags`, `platform`, `runner`, `entry_extension`, optional `playability`, `version`, `icon_path` (a file every app can read), `color`, `background`, `running`, `last_played_at`, `installed_at`, `has_update` and `is_self`. Kids mode lists only allowed apps. |
| `apps.get` | `apps.read` | `id` → `app` with the same fields as `apps.list` |
| `apps.launch` | `apps.launch` | `id`, `args` (up to 64 strings), optional `return` (default `true`: push the caller onto the return stack; `Mode::App` may pass `false` to replace its layer without pushing; `Mode::Launcher` rejects `false`) → `handoff: exit_to_run` on success. Unavailable required assets return `assets_missing` or `assets_offline` without a handoff. |
| `apps.resume` | `apps.launch` | `id` of the app in the background, optional `return` (same as `apps.launch`) → `handoff: exit_to_resume` |
| `status.get` | `status.read` | → `battery`, `network`, `bluetooth`, `audio`, `brightness`, `now_playing` |
| `downloads.list` | `status.read` | → `jobs` |
| `system.open` | `system.open` | `target`: `home`, `services`, `service_detail/ID`, `app_detail/ID`, `now_playing`, `profiles`, `power`, `store`, `store/search`, `store/updates`, `store/detail/KEY`, `settings` or `settings/CATEGORY`, optional `return` (same as `apps.launch`; `home` always clears the stack) → `handoff: exit_to_system`; kids mode opens only `home`, `profiles` and `power` |
| `device.set_volume`, `device.set_brightness` | `device.control` | `percent` (brightness 5–100) |
| `device.set_muted` | `device.control` | `muted`; the system UI service mutes as its Mute key does, so the key, the FN menu and the volume keys go on from it |
| `media.command` | `device.control` | `id`, `command` (`play`, `pause`, `next`, `previous`, `stop`, `seek` or `skipto` with `arg`) |
| `media.set_volume` | `device.control` | `id`, `percent` |
| `downloads.cancel`, `power.sleep` | `device.control` | `id` of the gizlet; nothing |
| `fs.external.volumes` | `fs.external` | Returns `volumes` with space information and `read_only` flag for `home`, `tf1` (4-partition cards), `tf2` and USB drives. In a [desktop session](#desktop-storage), the proxy lists ejectable drives and their current `eject_token`. The file manager gets its other locations from the mount table. |
| `fs.external.eject` | `fs.external` | Desktop only. Send `volume` and its opaque `token` from the displayed entry. Only `safe_to_remove: true` confirms safe removal. |
| `fs.external.ls`, `.stat`, `.mkdir`, `.rm` | `fs.external` | `volume`, `path` relative to it; `.rm` takes `recursive` |
| `fs.external.copy`, `.move` | `fs.external` | `volume` (source), optional `to_volume` (destination; defaults to `volume`), `from`, `to`, `overwrite`. Supports cross-volume transfers between `home`, `tf1`, `tf2`, and copying out of read-only USB drives; cross-volume `.move` refuses read-only sources and folders containing symlinks/special entries up front, publishes and syncs the destination before pruning verified source entries, and retains concurrently replaced/modified sources (`busy`). |
| `saves.list` | `saves.manage` | → each app's saves and their size |
| `saves.export`, `saves.import` | `saves.manage` | `app_id`, `dest_in_home` or `src_in_home`: a zip under `/home` |
| `saves.clear` | `saves.manage` | `app_id` |
| `packages.storage` | `packages.manage` | → the data partition's use |
| `packages.install_local` | `packages.manage` | `source` `home` with `path`, or `external` with `volume` and `path` |
| `packages.uninstall` | `packages.manage` | `id` of an app that is not running |
| `assets.volumes` | `assets.scan` | → `volumes` currently mounted removable/user volumes with L1 index status (`key`, `label`, `indexed`, `indexed_at`, `indexed_files`, `indexed_zips`, `scan_mode`) |
| `assets.refresh_index` | `assets.scan` | optional `volume`, `mode` (`fast` or `deep`) → refreshes L1 `asset-file-index/*.json.gz` only, never mutates L2/L3 |
| `assets.scan` | `assets.scan` | `rules_path` (relative POSIX path inside caller's read-only package root, ≤ 2 MiB, no symlinks or `..`), optional `volume`, `mode` (`fast` or `deep`), `cursor`, `limit` → `unindexed_volumes`, `results` (volume-relative `display_path`, ≤ 8 matches per entry, byte-bounded under `LINE_MAX`), `total_entries`, optional `next_cursor` |
| `store.install` | `store.install` | `repos` (1–200 repository keys; rejects `runtime`/`service`), optional `channel` (`stable` or `dev`) → one confirmation bar (or, where `/dev/gizlet-osd` is absent, defers the batch to `/run/gizlet/confirm` and hands off to `--open confirm` with `deferred: true`, `handoff: "exit_to_system"`), sequential `store_jobs` enqueue → `accepted`, `deferred` (when handed off), `handoff` (when handed off), `queued`, `already_installed`, `rejected` |

For an installed app, `runner` is the runtime repository key or ID as declared in the manifest, or `null` for a native app. `entry_extension` is the last filename extension in lowercase without the dot, or `null` if absent. Both fields are `null` for services and `.gzl` files awaiting unpacking. Older hosts may omit them. The proxy keeps the entry path and manifest arguments private. These fields describe the package even when it needs a local asset before it can run.

For installed apps with required asset slots, `playability` reports the same status as Home. `ready` means all required slots have a hosted pack or an available local binding. `missing` means a required slot has no binding or its file is missing on available storage, with no hosted copy to use. `offline` means a required slot is bound to disconnected storage and no other required slot is missing. The proxy omits the field for apps without required slots, services and pending archives. Older hosts also omit it, so absence alone cannot confirm that a ROM is present. This status reveals no slot names, asset paths or volume labels.

`apps.launch` refreshes the status on each request. Permission and parental checks take precedence over asset errors. On an asset error the launcher can stay open and refresh `apps.get` after the user supplies the data or reconnects storage.

The default `gizlet host mock` library includes a `gb` app with `runner` set to `github.com/gizlet/runtime-rag`, `entry_extension` set to `gbc` and `playability` set to `ready`. A launcher can distinguish it from a `gb` entry on the same platform and pass `args` such as `["--mode=hd2d-dynamic"]` to `apps.launch`. The runner receives those arguments after the manifest arguments. Set `playability` to `missing` or `offline` on an app in a custom `--apps` file to test launch errors.

Paths never leave their volume or `/home`: the proxy walks them with `O_NOFOLLOW` and refuses links, other filesystems and `..`. Errors carry a `code`: `permission_denied` (with the `permission` it needs; without one, the app answered a confirmation with a wrong sequence and may not ask for another until the next boot), `kids_mode_blocked`, `invalid_params`, `not_found`, `assets_missing`, `assets_offline`, `user_cancelled` (B or Home on the confirmation bar), `busy` (the package runs), `space_exhausted`, `too_large` (a file bigger than the volume's filesystem takes, such as FAT32's 4 GiB), `io_error` or `internal`.

Events come with `status.read`: `status.changed` (checked every 2 seconds), `downloads.changed` (every half second while one runs) and `now_playing.changed`. Every app with a socket hears `session.handoff`, with the `next` program and `grace_ms`, when the screen is about to go to another program. Whatever holds the screen then, socket or not, is ended 1.5 seconds later if it has not quit: an app that ran the asking one with `gizlet run` as well.

An answer of `exit_to_run`, `exit_to_resume` or `exit_to_system` means: save and exit now, and the session starts what was asked for, then the launcher again. The same 1.5 seconds apply before it is ended.

Programs that do not speak the socket can run `gizlet host COMMAND [--json]`, which asks through the app's broker (`GIZLET_BROKER`) with the same permissions: `hello`, `apps`, `app ID`, `launch ID [--no-return] [-- ARGS]`, `resume ID [--no-return]`, `status`, `downloads`, `open TARGET [--no-return]`, `volume set N`, `volume mute on|off`, `brightness set N`, `sleep`, `media ID COMMAND`, `media-vol ID N`, `download-cancel ID`, `fs volumes|ls|stat|mkdir|copy|move|rm ...` (`copy`/`move` take optional `--to-volume VOLUME` and `--overwrite`), `saves list|export|import|clear ...` and `pkg storage|install|uninstall ...`. It prints the result as JSON and exits with 77 when refused and 2 for wrong arguments.

### For launcher authors

- On a computer, `gizlet host mock --socket PATH` serves the protocol with made-up apps, status and downloads, and prints what a real device would do; `--apps FILE` (a JSON list), `--kids`, `--mode launcher|preview|app`, `--grant all|LIST`, `--decline` (every confirmation is cancelled), `--lock-out` (every one is refused as for an app that answered one wrongly), `--volume DIR` and `--home DIR` shape it. Run the launcher with `GIZLET_HOST_SOCK=PATH`.
- Browsing the Store needs no permission: `gizlet network site` gives the origin to ask the public Store API, and `gizlet store install LINK` installs after the person confirms, as from any app.
- Desktop music: connect to `/run/gizlet/app.sock` as any app does, and lower or mute it while `other-audio on` says something else plays.
- Quit to start an app or a system page rather than run it yourself: the session gives it the whole device and brings the launcher back with `return_context`.
- A launcher is updated from the built-in Launcher, never in place: to offer its own update, send the person to `store/updates` with `system.open`, which ends it so the package can be replaced. A new version that fails to start falls back to the built-in home as above.

## Changes from a computer

Gizlet for macOS and the Gizlet Launcher for Windows manage a card in a computer: they read what is installed from the data partition, install, update and uninstall apps on it directly, and write services and system updates into `/data/device/inbox/`, which the handheld installs at its next boot, offline, with its own installer. Desktop apps from before direct installs put apps in the inbox too, which the handheld still installs. [Inbox](crates/packages/src/inbox.rs) · [Card layout](../soc/rockchip/rk3326/README.md#the-card-in-a-computer)

| Path | Holds |
| --- | --- |
| `/data/device/inbox/plan.json` | The changes to make, in order, written by the desktop |
| `/data/device/inbox/*.gzl` | The packages the plan installs |
| `/data/device/inbox/system-<tag>/` | A system update: `manifest.json`, `manifest.json.sig` and the Runtime image and Launcher bundle they name |
| `/data/device/inbox/results.json` | How each change of the latest plan ended |
| `/data/device/info.json` | What the handheld is and runs, for the desktop |
| `/data/device/store/inbox-names.json` | The names of the programs the latest plan changed, for Settings after an uninstall |
| `/data/profiles/<id>/launcher/inbox-stars`, `/data/device/inbox-stars` | Left by earlier Gizlet OS and desktop apps, which starred apps on Home. The inbox at every boot and the Launcher when it starts delete them unread |
| `/data/device/store/pending.json` | The origin an install is about to record, while it replaces the installed version |

### Apps installed on a computer

On a card whose boot partition's `features` says `card-install` (Gizlet OS 0.5.2 and later), the desktop's `gizlet-card` installs an app the way `gizlet install` and the Store install it here, writing the same files through the same intermediate names, so the handheld's own recovery finishes an install the computer could not:

1. It checks everything `gizlet install` checks (the package's checksums, its `CHECKSUMS`, its ID, that it is an app, its target and tier, a static musl entry). Like every install, it replaces what has the ID, wherever that came from.
2. It writes the origin it is about to record to `/data/device/store/pending.json`, with the installed version's stamp (its `manifest.json`'s modification time), unpacks the package into `/data/device/packages/apps/.install-…`, moves the installed version aside as `.old-<id>`, puts the new one in its place and deletes the old one.
3. It records the origin in `/data/device/store/origins.json`, or forgets it for a `.gzl` file, and deletes `pending.json`.
4. It stars nothing: Home orders apps by recent play and install time. Earlier desktops wrote a starred app's ID to `launcher/inbox-stars` or `/data/device/inbox-stars`, which the handheld now deletes unread.

The files are as the handheld writes them: the package's folders 0755, its files 0755 when their zip mode is executable and 0644 otherwise, the entry 0755, all root's; `packages/` and `packages/apps/` 0711 when the install creates them; `origins.json` and `pending.json` 0600. An uninstall moves the app's folder aside as `.remove-…`, deletes it and forgets its origin; every profile keeps its saves.

At every boot, `gizlet inbox apply` first finishes whatever an install or removal cut short, as every `gizlet` command that changes apps does: it deletes staging and removal folders, puts `.old-<id>` back when `<id>` is missing and deletes it otherwise, then records the origin in `pending.json` if the installed `manifest.json` is no longer the one it names, and drops it if it is. A card pulled out of the computer mid-install therefore boots with the version it had or the new one, each with its origin, never between the two. It then deletes, unread, any `inbox-stars` file earlier versions left for the device or for the profile the boot mounted.

### The inbox

At every boot, once `/data` is mounted and the installed services are registered, `gizlet-inbox.service` runs `gizlet inbox apply` beside the session, whatever `boot.ini` starts. After finishing what an install cut short (see above), it makes the plan's changes in its order:

- **uninstall** removes the app or service as `gizlet uninstall` does: every profile keeps its saves or a service's state. One that is not installed counts as done.
- **install** checks the file's size and SHA-256 against the plan, then everything `gizlet install` checks: `CHECKSUMS`, the ID, kind and version the plan names, and the target and tier. An install over an installed version updates it. It replaces what is installed with its ID, wherever that came from, and every profile keeps its saves. A Store package, one whose change names `repo`, `repository_id` and `channel`, is installed as the Store installs: `/data/device/store/origins.json` records it with that repository, GitHub's id and the channel, over any earlier record, so the Store updates it later. A package without them installs as a file. A `"favorite"` is accepted and ignored: Home orders itself by recent play and install time, so nothing is starred and the inbox never writes the Launcher's `settings.ini`. Services were confirmed on the computer, so the handheld does not ask again; a new service starts and starts at boot, as from `gizlet install`.
- **system** verifies `manifest.json.sig` with the built-in Launcher signing key, never `/data/device/settings/allowed_signers`, and the sizes and SHA-256 hashes of the Runtime image and Launcher bundle, then stages them as a downloaded system update is staged, linking the files rather than copying them. It takes effect at the next restart, with the same trial and rollback. A release that is already running, or older than what runs, counts as done; a development release on the stable system update channel is rejected.

Each change ends as `done`, `rejected`, never tried again, or `deferred`, tried again at the next boot: an app that is running, or a service whose settings program is open, waits, and so does a system update while another is staged for the restart. A rejected or deferred change has a `code` (`checksum`, `target`, `tier`, `id`, `signature`, `space`, `running`, `invalid`, `missing` or `failed`; earlier Gizlet OS also rejected another repository's ID as `origin`) and a `message`. A done change has neither. Earlier Gizlet OS, which starred favorites, recorded an install it could not star as `{"status": "done", "code": "star", "message": "installed, but not starred: ..."}`; the Launcher still reads that code in results it finds. A change this Gizlet OS cannot read is rejected as `invalid` and the others are still made. As each change finishes, `results.json` records it and its file is deleted, so an apply cut short by a power loss goes on at the next boot with the changes left. `finished` stays null while changes remain. Once every change has finished, `plan.json` and every package and system update go, and `results.json` keeps the plan's results until the next plan. At every boot, inbox entries the plan does not name, such as the parts a desktop write cut short left, are deleted. A plan with a newer `schema` than this Gizlet OS applies is left as it is; a `plan.json` that cannot be read at all is deleted with the rest of the inbox, and the journal says why (`journalctl -u gizlet-inbox`).

`device/info.json` is written at every boot after the inbox, after every install, update or uninstall, once the Launcher of a system update starts, and whenever the [system update channel](#system-update-channel) is set:

```json
{
  "schema": 1,
  "updated": "2026-12-07T09:41:00Z",
  "model": "R36S V30",
  "targets": ["aarch64-unknown-linux-gnu", "aarch64-unknown-linux-musl"],
  "tier": "lite",
  "base": "v0.5.0",
  "launcher": "v0.5.0",
  "runtime": "v0.5.0",
  "system_channel": "stable",
  "inbox": 1,
  "unprivileged": true
}
```

`model` is the device tree's model without its leading `Game Console`, `base` the read-only base system's release tag, `launcher` and `runtime` the ones this boot runs (null where a build carries none), `inbox` the highest `plan.json` schema this Gizlet OS applies, and `unprivileged` that apps and services run as their own users, not root ([Users and permissions](#users-and-permissions)); it is missing on an OS where they run as root.

While the changes are made, Home shows a banner with how many have finished. Afterwards it says they are done, or how many were not, or, for results an earlier version wrote, how many installs it could not star, for twelve seconds on Home, once a boot; Settings → Store lists every change of the latest plan with how it ended, and the desktop app that wrote it. When it starts, takes in another profile or sees the inbox change, the Launcher deletes, unread, any `inbox-stars` file left for the device or for its profile.

## Remote Connection

**Settings → Remote Connection** holds two ways in: **Wi-Fi Access**, a web page and an API for the whole handheld, for the Gizlet account it is signed in to, and SSH below it. Both belong to the device and stay as they are set across reboots. [Settings](src/remote_ui.rs) · [Service](crates/remote/src/lib.rs) · [Who may use it](crates/remote/src/lan.rs)

Signed out, the page offers **Sign In to gizlet.io**, the same device-code sign-in as [Gizlet Account](#gizlet-account), and nothing listens on the network. Signed in, Wi-Fi Access is on until switched off, for the macOS and Windows Launchers, which find the handheld themselves and connect over HTTPS. Without a network the page says it waits for Wi-Fi and goes to Wi-Fi settings. **Browser Access**, below, lets browsers in too; it stays off until switched on, because browsers connect over plain HTTP, and on a network someone else controls their traffic could be read or changed. With it on, the page shows the addresses, `http://IP` (an IPv6 address only on a network without IPv4) and `http://NAME.local` below it, and A on **Scan with a Phone** shows the address as a QR code over the whole screen; switched off, the browsers' sessions end. The computers and browsers connected are listed below, each with when it last asked for something; A on one disconnects it, and it has to confirm with gizlet.io again to come back. While it runs, a globe in the status bar shows on every page. When a computer or browser connects, when the web page installs, updates or uninstalls a program or updates the runtime or the Launcher, and when gizlet.io signs the handheld out, the handheld says so in a toast.

A browser that opens an address while Browser Access is on gets a page that signs in through gizlet.io (while it is off, the page says where to turn it on): the handheld sends it to `gizlet.io/device/lan` with a nonce, the site checks that the handheld belongs to the signed-in account and asks to **Open Handheld**, then sends the browser back to `/lan/callback` with a ticket, which the page trades for a session cookie (`HttpOnly`, `SameSite=Strict`, 12 hours). The macOS and Windows Launchers find the handheld by DNS-SD (`_gizlet._tcp`, the start of its LAN key in `k`), connect over HTTPS on port 443, accept only the certificate with the key gizlet.io lists for it, and sign in with a ticket of their own account for a bearer token. Then the page shows its usual tabs, with the account in its header and **Disconnect This Browser**:

| Tab | What it does | Over SSH |
| --- | --- | --- |
| Files | The whole file system as root, from `/`; a folder made or a file uploaded in a profile's home is the home user and group's (0750, 0640), readable and non-executable for apps, and in an app's saves or a service's state that package's user's; with shortcuts to the home folder, the TF2 card while mounted, the current profile (`/run/gizlet/profile`, each app's saves in `apps/`) and `/data/device`. Lists (symbolic links with where they point), uploads files and folders, downloads files with `Range` and folders or selections as a zip, renames, creates folders and deletes. A `.gzl` installs from its row, a `.sqfs` becomes the runtime and a `.gizlet` updates the Launcher | `ls`, `scp`, `mv`, `rm -r` |
| Programs | Games, apps and services with their version, size and source. Drop a `.gzl` to install or update it, with nothing to confirm on the handheld. Open an app on the screen; start or stop a service and set it to start at boot; uninstall, keeping every profile's data | `gizlet install`, `uninstall`, `start`, `service` |
| System | Versions, the update channel and storage. Upload a runtime 1 image (`.sqfs`), which apps opened afterwards use, or a signed Launcher bundle (`.gizlet`), which runs once the handheld restarts, as the boot selects the Launcher release. Restart the Launcher or the handheld; the page reconnects by itself | `gizlet system reload-runtime`, `gizlet update`, `systemctl restart gizlet-session`, `reboot` |
| Logs | This boot's journal, all of it or one unit's: Remote Connection, the AI gateway or a service; or the Launcher's and its apps' console, which boot-session copies to `/run/gizlet-session.log` (the first 256 KiB of each run) rather than the journal. The last 500 lines, then followed; pause, search and download | `journalctl -b -u UNIT -f`, `tail -f /run/gizlet-session.log` |

The service is `gizlet remote serve`, run as root as the transient unit `gizlet-remote.service`. The switch writes `/data/device/settings/remote.json` (`{"enabled": true}`, on when there is none; `"browsers": true` once Browser Access is on) and starts or stops the unit; signing in turns it on, and `gizlet service boot` and the Launcher start it while the device is signed in and the switch is on, so it updates with the Launcher. It listens on port 80 for browsers, or 8080 when 80 is taken, and on 443 with HTTPS for computers, or 8443, for IPv4 and IPv6, and writes its ports and process to `/run/gizlet/remote.json`. It stops by itself when the device signs out or the switch goes off, and announces itself through `/run/systemd/dnssd/gizlet.dnssd` while it runs.

Uploads go in 8 MiB chunks to `.NAME.ID.gizlet-part` beside where they go, which listings never show, take their name once the last chunk is written and synced, and go on from the last whole chunk after a dropped connection. An upload that cannot succeed is refused before it starts: a name taken (the page asks whether to replace it), FAT32's 4 GiB - 1 byte, a name the filesystem refuses (FAT32, exFAT and NTFS take no `\ : * ? " < > |`), or too little room; the data partition keeps 256 MiB free for the system. Each upload carries a token from its page, so asking again after a lost answer goes on with it, and two files sent to one place are two uploads. Uploads are told apart by their folder's device and inode, so `/home` and `/run/gizlet/profile/home` are one destination. An upload nothing comes for may be replaced by another page after 30 seconds, and is cancelled after 15 minutes. Uploads stay private until complete on filesystems with Unix permissions. Replacements preserve ordinary permission bits outside the profile home and drop special bits. Writes never follow links inside app-owned or group- or world-writable directories. Packages and images uploaded to be installed go to a folder of their own under `/data/device/remote-uploads`, deleted once used; the service empties that folder when it starts. Files of `/proc`, `/sys` and the like, whose sizes say nothing of what reading gives, are read whole (up to 32 MiB) to download or zip. Deleting never follows a symbolic link, and refuses to empty another filesystem mounted below. While files move or a program installs, the handheld does not dim or sleep on its own, through an `awake` lease on `/run/gizlet/power.sock` released 30 seconds after the last; the power key still sleeps it.

Installing a package, `POST /api/install` with `{"path": "/..."}`, replaces what is installed with its ID, wherever that came from, and every profile keeps its saves. A desktop Launcher that downloaded it from the Store adds `"origin"`, the entry `origins.json` keeps for it: `repo`, `version` and `sha256`, and optionally `repository_id`, `category`, `tag` (`v` and the version when missing) and `channel` (`stable` or `dev`, stable when missing). The handheld's Store records it under its own lock once the package is installed, recoverably as its own installs do, over any earlier record, so updates and the channel follow that Store entry; the answer then says `"origin_recorded": true`. An origin whose version or SHA-256 is not the package's installs nothing. Without one the package installs as a file and its record goes, as with `gizlet install`. Gizlet OS before this ignores `origin` and answers without `origin_recorded`, so a desktop then writes the record itself.

Only the handheld's own account gets in ([who may use it](crates/remote/src/lan.rs)):

- **The LAN key.** Signing in makes an ECDSA P-256 key and a self-signed certificate in `/data/device/store/lan-key`, readable only by root; signing out deletes it. The handheld tells gizlet.io the SHA-256 of its SubjectPublicKeyInfo with `lan` in `PUT /api/v1/me/device`, together with its name, addresses and the switch: when it signs in, when the service starts, when its network changes, when the switch goes off, and with each account check.
- **Tickets.** gizlet.io signs a ticket (an EdDSA JWT: the account, the handheld's key, a nonce the handheld gave out, and whether a computer or browser asks) only for a computer or browser of the account the handheld is signed in to. The handheld checks it without a network: the signature with gizlet.io's built-in key or one listed at `/api/v1/lan/keys` (kept in `/data/device/store/lan-keys.json`), its own key, its own account, and a nonce it gave out to the same address less than two minutes ago by the monotonic clock and never took back, so a wrong clock does not matter and a ticket copied off the network cannot be redeemed from elsewhere. A computer's ticket is good only over HTTPS and a browser's only over HTTP with the cookie that holds its nonce. Keys root adds to `/data/device/settings/lan-keys.json` are trusted too, for development and tests.
- **Sessions.** Random tokens kept in memory for 12 hours, each good only from the address it was opened from, and ended by a restart, a sign-out, the switch or the handheld's list; a log followed or a file on its way to a session stops when it ends. Every `/api/` request without one is refused (401). Browsers are served over plain HTTP, as they cannot check the handheld's own certificate, so they get in only while Browser Access is on: someone on the same network who can intercept a browser's traffic could read or change it, as on any HTTP page. A nonce is good only from the address that asked for it, so a copied ticket cannot be redeemed elsewhere. Computers check the key and use HTTPS only. The Launcher reads who is connected from `/run/gizlet/remote-clients.json` and disconnects a client by creating `/run/gizlet/remote-disconnect/ID`.
- **The account.** Every 10 minutes while the service runs, the handheld asks gizlet.io whether its session is still good; when the account page signed it out, it signs out here too, deletes the key, ends every session and stops.

Web pages elsewhere cannot use a session: `Host` must name the handheld by an IP address, `localhost` or its own name, alone or with `.local` (421 otherwise), so a site that points its own name at the handheld is refused, and a request that changes something and names another site as its `Origin` is refused (403); `curl` and other tools are served. The page loads nothing from the internet, and files opened in the browser are served sandboxed, HTML and SVG never inline.

On a computer the Launcher runs the service as a child process while signed in and switched on (it is off until switched on there), from ports 8080 and 8443. `GIZLET_REMOTE_PORT` and `GIZLET_REMOTE_TLS_PORT` choose the ports (0 for any free one) and `GIZLET_REMOTE_HOST` one address to listen on, such as `127.0.0.1`. The web page's files are [crates/remote/src/web](crates/remote/src/web), built into the program.

## Gizlet Account

**Settings → Gizlet Account** signs the handheld in to gizlet.io. This is optional: browsing and installing never need an account. One account serves the whole handheld, every profile included: the Store's Fame, likes, ratings and comments, apps' [AI](#ai-for-apps) and, later, cloud sync use it. Kids mode has no Settings, so a child cannot change it. The page shows an address and a code. Open the address on a phone or computer signed in to gizlet.io, enter the code and approve it. Signed in, the handheld's downloads count toward the account's [Fame](https://gizlet.io/blog/earn-fame), and so do the downloads it made before. Every package download from the official site sends `X-Gizlet-Device` with a random ID kept in `/data/device/store/device-id`. After sign-in it also sends the session, kept in `/data/device/store/session` and readable only by root. curl reads it from that file, so it never appears on a command line. Like other device credentials, the ID and the session go only to the [current site](#gizlet-site). A request that carries them follows no redirect: when the site sends a download elsewhere, it continues there without them. The session does not expire with time: it lasts until the handheld signs out, the account page on gizlet.io signs it out, or the account is deleted. When the Launcher starts and when the Store opens, the handheld asks the site whether the session is still good, and forgets it if not. Signed in, the handheld tells the account what it is with `PUT /api/v1/me/device`: its hostname, the model and the Launcher release that Settings → System shows. gizlet.io's account page lists it by that name. It says so on signing in, each time the session turns out good, and when the hostname changes in Settings → System; a report that fails waits for the next, and changes nothing else. **Sign Out** forgets the session at once and ends it on gizlet.io as soon as the site can be reached, at the latest the next time the Launcher starts or the Store opens online; the device ID stays. `gizlet store login` and `gizlet store logout` do the same from a shell. [Account](crates/account/src/lib.rs)

## AI for apps

Apps on the handheld reach chat, speech, voices and transcription through one OpenAI-compatible API at `http://127.0.0.1:8766/v1`, with no key of their own: point an OpenAI SDK there and pass any non-empty key. The gateway forwards each request to the [official site](#gizlet-site) with the handheld's Gizlet session, and gizlet.io completes it with the OpenRouter account that Gizlet account connected at `<site>/account`. [AI gateway](crates/ai/src/lib.rs)

```js
import OpenAI from "openai";
const client = new OpenAI({ baseURL: "http://127.0.0.1:8766/v1", apiKey: "gizlet" });
```

| Endpoint | Gives |
| --- | --- |
| `GET /v1/models` | The models the account can use. Each has `types`: `chat`, `speech` and/or `transcription` |
| `POST /v1/chat/completions` | A reply as JSON, or as SSE chunk by chunk with `stream: true` |
| `GET /v1/audio/voices?model=author/slug` | The voices a speech model takes |
| `POST /v1/audio/speech` | Audio in the requested format |
| `POST /v1/audio/transcriptions` | Text from a multipart recording |

Apps choose their own models and voices from these lists; the gateway passes names through. The model `gizlet/test` answers every endpoint with fixed content at no cost, even before OpenRouter is connected: use it while building an app. Request bodies take up to 1 MiB, a transcription's recording up to 26 MiB. When an app disconnects, the request to gizlet.io ends with it, also before the first token.

**Settings → Gizlet Account → Allow Apps to Use AI** turns AI on for every app in every profile; it is off until turned on, and kept in `/data/device/settings/ai.json`. The page shows whether the account connected an AI provider and, if not, where to connect one. **Test Chat and Speech** asks the gateway for a streamed reply and speech from `gizlet/test`, which checks the gateway, the site or mirror and the session, and plays the speech on the speaker. `gizlet ai status`, `gizlet ai enable` and `gizlet ai disable` do the same from a shell.

Errors come in OpenAI's format, `{"error": {"type", "code", "message"}}`, with a `message` in the current profile's language that apps can show as it is:

| Status | `code` | When |
| --- | --- | --- |
| 403 | `ai_disabled` | Allow Apps to Use AI is off |
| 401 | `account_required` | The handheld is not signed in to Gizlet |
| 401 | `account_expired` | gizlet.io no longer knows the session: it was signed out on the account page, or the account was deleted |
| 403 | `openrouter_unlinked` | The account connected no AI provider; `message` says to open `<site>/account` and connect OpenRouter |
| 402 | `insufficient_credits` | The OpenRouter account is out of credits |
| 429 | `rate_limited` | OpenRouter's rate limit |
| 503 | `offline` | gizlet.io cannot be reached |
| 502 | `upstream_error` | gizlet.io failed otherwise |
| 413 | `request_too_large` | The body passed its limit |
| 403 | `forbidden_origin` | A browser sent it for a web page |
| 400–499 | as gizlet.io said | The request itself was wrong, such as an unknown model: passed on as it came |

The gateway listens on `127.0.0.1` only and answers only requests whose `Host` is `127.0.0.1:8766`, so other devices cannot use it, and refuses any request a browser sends for a web page (one with `Origin`, or `Sec-Fetch-Site` other than `none`), so pages cannot spend the credits either. Web apps on the handheld cannot call it. Every program on the handheld can, and spends from the account's OpenRouter credits. It is `gizlet ai serve`, run as the transient unit `gizlet-ai.service`, which `gizlet service boot` and the Launcher start with `systemd-run` when it is not running, so it updates with the Launcher release. It reads the switch and the session on every request: signing in or turning AI on takes effect at once.

## Gizlet Site

Open **Settings → Network → Gizlet services** to choose the **Region** and **Official mirror** for the whole handheld. Region can follow public-IP detection or a manually selected territory. The mirror can follow the effective region or stay pinned to `gizlet.io` or another official site in the discovered list. This page shows the effective region and domain, including while offline. Settings survive restarts and apply to every profile.

Automatic detection races five public RFC 5389 STUN servers in parallel (`stun.miwifi.com:3478`, `stun.chat.bilibili.com:3478`, `stun.hitv.com:3478`, `stun.qq.com:3478`, and `stun.cloudflare.com:3478`; overridable with `GIZLET_STUN_SERVERS` for offline tests) to discover the device's public UDP endpoint (`ip:port`), then maps the IP offline to a two-letter ISO region code using the embedded RIR allocation table (`assets/rir-geoip.bin`, built from AFRINIC, APNIC, ARIN, LACNIC and RIPE NCC delegated statistics by `devops/scripts/update_rir_geoip.py`). A complete result is cached in `device/settings/site-location.json` and shared across processes for 10 minutes or until the network connections or addresses change (incomplete results keep the last known region without carrying a stale UDP endpoint and retry after 30 seconds), and root also publishes the latest endpoint as 0644 JSON at `/run/gizlet/public-endpoint.json` (`gizlet network endpoint [--json]`) so background services can reuse it without re-querying STUN. The regional mirror table comes from the `sites.gizlet.io` DNS TXT record queried by racing IP-literal DoH resolvers (`https://223.5.5.5/resolve` and `https://1.1.1.1/dns-query`) in parallel, with entries such as `cn: gizlet.cc`. The OS caches the mirror list for an hour and keeps the last good list when a refresh fails. The default site is `https://gizlet.io` when no region is known, the effective region has no mapping, or a pinned host is removed from the list. **Refresh detection and site list** runs both lookups again. The territory names come from [Unicode CLDR 48](https://github.com/unicode-org/cldr-json/tree/48.0.0/cldr-json/cldr-localenames-full/main) under the [Unicode License v3](UNICODE-LICENSE.txt).

The public Store API, Gizlet-hosted Store downloads and artwork, account sign-in, and system update checks and downloads all use the current site. Changing sites invalidates the previous system update check. A transfer already in progress keeps its original site selection. When downloading versioned system updates from `https://gizlet.cc`, the Launcher and `gizlet update` send `X-Gizlet-Download-Redirect: 1` and accept one HTTP 307 to the identical release path on `https://dl.gizway.com`, with optional signed CDN query parameters (retrying once from `https://gizlet.cc` if the redirected download returns HTTP 403). The Launcher verifies the manifest signature and artifact hashes as usual.

System services can run `/usr/bin/gizlet network site` before making a first-party request. Standard output is one site origin followed by a newline, with no path or trailing slash. The command uses device preferences and the official site list. Clients sending device credentials must use that origin and reject cross-origin redirects. For development and testing, setting `GIZLET_MIRROR` to any valid `http://` or `https://` origin (without a path) overrides all first-party requests in the current process—including `gizlet network site`, Store, system updates, and account sign-in—skipping region detection and `sites.gizlet.io`; it is not persisted and is stripped from launched apps. Plain HTTP is only permitted when `GIZLET_MIRROR` itself is an `http://` origin and the request targets that exact origin.

## Services

A service is a background program packaged with manifest schema 2 and `"kind": "service"`. Install it with `gizlet install FILE.gzl`. Systemd runs it while the launcher hands the screen to an app or restarts. Open Services from the icon below the app shelf, or use `gizlet service`, to see and control installed packages. A service's page has **Open settings**, which hands the screen to the service's own settings program, above its **Running** and **Start at boot** switches. System features such as Wi-Fi and SSH have their own pages in Settings. [Services](crates/packages/src/services.rs) · [Commands](crates/cli/src/lib.rs)

| Path | Holds |
| --- | --- |
| `/data/device/packages/services/<id>/` | The installed package, for every profile |
| `/run/gizlet/profile/services/<id>/` | Its state and configuration in the current profile, kept across updates and uninstalls; its user's, 0700 |
| `/run/gizlet/profile/enabled-services` | Lists it while the current profile starts it at boot |
| `/run/gizlet-services/<id>/` | Its sockets and other runtime files: created as it starts, removed when it stops |
| `/run/systemd/system/gizlet-service-<id>.service` | Its systemd unit, written by `gizlet` |

The read-only base cannot keep units in `/etc`, so `gizlet` writes each service's unit to `/run/systemd/system`, and `gizlet-services.service` (`gizlet service boot`) writes them again on every boot, after the data partition is mounted. It then starts the services the current profile starts at boot, whatever `boot.ini` starts. Only the current profile's services run: switching profiles stops them all before the restart.

### For service authors

The unit runs `gizlet service exec <id>`, which replaces itself with the package's `entry`, with no terminal or display. A dynamically linked entry runs through Gizlet runtime 1's `gizlet-run`, as an app's does.

On Gizlet OS the service runs as its own user (see [Users and permissions](#users-and-permissions)), with no supplementary groups and only the kernel capabilities its manifest declares, from `CAP_NET_ADMIN`, `CAP_NET_BIND_SERVICE` and `CAP_NET_RAW`. The unit has no `User=`, since systemd resolves it by name and the base names no service user: it starts `gizlet service exec` as root with `CapabilityBoundingSet=` holding the declared capabilities and `CAP_SETUID CAP_SETGID CAP_SETPCAP CAP_CHOWN`. `gizlet service exec` gives the runtime and state folders to the service's user, drops every other capability from the bounding set, sets no supplementary groups, then becomes that user, keeping the declared capabilities permitted, effective, inheritable and ambient, so the entry and what it runs have them. A service that declares none keeps no capabilities and gets no new privileges. Its `XDG_CACHE_HOME` is `/data/device/cache/apps/<id>`. A service has no `GIZLET_BROKER`, so its `gizlet` only runs what needs no root, and `gizlet network site`, which reads the origin root publishes in `/run/gizlet/site` (0644) at boot and whenever it works out the site again. Unprivileged ICMP sockets work for every service. It gets:

| Environment | Value |
| --- | --- |
| `GIZLET_SERVICE_ID` | Its ID |
| `GIZLET_SERVICE_DIR` | The package folder, also the working directory; treat it as read-only, since an update replaces it |
| `GIZLET_STATE_DIR` | `/run/gizlet/profile/services/<id>`, mode 0700: the current profile's state and configuration, which survive updates, uninstalls and reboots. `HOME` points here too |
| `GIZLET_RUNTIME_DIR` | `/run/gizlet-services/<id>`, mode 0700: sockets, PID and lock files. Empty at every start |

- Keep everything the service writes in those two folders. Each profile has its own state folder, so the same service may find another account or configuration after a switch. `/tmp` is private to the service and emptied when it stops. Other paths are outside the package, and uninstalling does not remove them.
- Write logs to standard output or error; they go to the journal (`gizlet service logs ID`).
- Stay in the foreground. A crash restarts the service two seconds later, up to five times a minute. Exiting with status 0 stops it without a restart.
- Stopping, updating and uninstalling send SIGTERM to the service and every process it started, then SIGKILL after 15 seconds. Shut down within that time and release what the service holds.
- Installing a service starts it and sets the current profile to start it at boot. An update stops the running version, replaces the package, and starts the new version if the old one ran, keeping the state and the boot choice. A new version that exits, even with status 0, or fails within three seconds is replaced by the previous one, which starts again; a new service that does not start is not installed. The journal keeps the failure.

### Settings

Every service provides a settings program, its own full-screen interface for signing in and changing its configuration. The package names it in `manifest.json` as `"settings"`, from `settings` in its `[[packages]]` entry of `gizlet.toml`. Gizlet OS has no other way to configure a service.

- **Open settings** on the service's page, `gizlet start ID` over SSH, or `gizlet run ID` and `gizlet service settings ID` in the foreground run it as an app runs: the launcher hands it the screen, a dynamically linked program runs through Gizlet runtime 1's `gizlet-run`, and pressing Home (FN) or exiting brings the launcher back. Draw with the runtime's raylib, as apps do, at 640×480, with the D-pad, A and B, following `GIZLET_SWAP_AB`.
- It runs as the service's user, with the app groups, in the package folder with the service's own environment: `GIZLET_SERVICE_ID`, `GIZLET_SERVICE_DIR`, `GIZLET_STATE_DIR` (also `HOME`) and `GIZLET_RUNTIME_DIR`, where the running service keeps its sockets, plus `GIZLET_LANG` and `GIZLET_SWAP_AB`. Keep the configuration in `GIZLET_STATE_DIR`, or talk to the running service through its runtime folder. It may start, stop and restart its own service with `gizlet service`.
- While it runs, installing an update of the service or uninstalling it is refused until it exits, so the package is not replaced under it.
- A service without a settings program, made before this rule, is not installed: `gizlet install` says it is not compatible with this Gizlet OS and needs a newer version. One already installed keeps running, and its page says it needs an update.

### Uninstalling

`gizlet uninstall ID` first turns off start at boot in the current profile, then stops the service and every process in its control group and checks that none remain. It then removes the unit and deletes the package and the runtime folder. Every profile keeps its state folder and boot choice, so installing the service again goes on from there. Apps, their saves, other services and system services are untouched. If a step fails, it stops there and says what is left and what to do. If the service cannot be stopped, nothing is deleted, and it no longer starts at boot: restart the device, then uninstall again. If a file cannot be deleted, the service is already stopped, unregistered and no longer listed: fix the file and uninstall again. Until then it cannot be installed again. If an update is cut short before its new version is confirmed to start, the next `gizlet` command or boot puts the previous version back, and starts it again if it was running earlier in the same boot. A new service whose first start was cut short is removed again before boot could start it, and an uninstall cut short is finished.

## System menu

Press FN — or, on Player 1 controllers without a dedicated physical FN / Home button (neither `BTN_MODE` nor `KEY_HOMEPAGE` advertised on the controller group or its sibling nodes, such as Anbernic RG351MP or retro external gamepads), hold SELECT alone for 1.5 s (a system-reserved virtual-FN gesture synthesized by `gizlet-inputd` into `BTN_MODE`; short SELECT taps emit a 50 ms pulse on release, and `SELECT` chords such as `SELECT+X` or `SELECT+START` flush `SELECT` first and pass straight through; controllers advertising `BTN_MODE` or `KEY_HOMEPAGE` pass `SELECT` straight through at zero latency) — at any time for the system menu, drawn above whatever is on the screen; FN again, B or **Continue** closes it. It is a sheet along the right edge, in the Launcher's colours (its dark or light theme, and kids mode's greener ones), so the left of the game stays in sight. Top to bottom it has, when they apply:

| Row | When | What it does |
| --- | --- | --- |
| **Continue** | An app is in front | Closes the menu |
| **Go Home and Keep Playing** | The app in front declares background audio and plays | Sends it to the [background](#background-audio) and brings the Launcher back |
| **Quit** *app* | An app is in front | Ends the innermost app: RetroArch started from the Emulation Center goes back to the Emulation Center |
| **Now Playing** | Something plays or is paused | Its cover and title, ⏮ ⏯ ⏭ ⏹ (those the app accepts), and on the Launcher **Open** for an app in the background |
| **Download** | A download runs or waits | Its progress; A opens its app (asking first over a game), X cancels it |
| **Volume** | Always | The volume the volume keys change |
| **Brightness** | Always | The backlight |
| **Music Volume** | Something plays or is paused | That app's own volume, kept per app in the profile's `media-volumes` |
| **Sleep · Restart · Power Off** | Always, at the bottom | Up from Continue reaches it. Sleep goes at once (gizlet-power's `sleep`, once every button is up); it shows when the kernel can suspend to RAM and gizlet-power runs. Restart and Power Off ask first in the menu, starting on Cancel, and warn when an update is being written (`/run/gizlet-ota.lock` held), when a staged update installs on restart, when the app in front will quit and when a download will stop. Yes ends the apps in front, the innermost first, waits up to 3 seconds for them, then runs `systemctl reboot` or `poweroff`; the menu says so meanwhile and takes no presses. A child's profile gets Sleep alone |

The hints at the bottom name the buttons as the Launcher's do, following the A/B swap.

While the menu is up it takes every controller and keyboard (`EVIOCGRAB`), so the app in front sees no input; the app keeps running and hears `focus off` (raylib's `IsWindowFocused()` is false, Flutter is `inactive`). When the menu closes, the devices are let go once every button is up, and each stick that moved meanwhile is sent as it was and then as it is, so nothing stays held. A controller's Guide button that reports `KEY_HOMEPAGE` (Xbox over Bluetooth) is FN too.

While the menu is up, the service holds gizlet-power's `awake` lease, as gizlet-power cannot see presses the menu takes: the screen neither dims nor sleeps under it. A menu left alone for a minute closes.

An app that takes a controller for itself (`EVIOCGRAB`) keeps FN's presses from the service, which then sees FN held only in the controller's key state (`EVIOCGKEY`, checked every 40 ms while such an app is in front). The menu could not have that controller either, so FN ends the app, as before the system menu.

`gizlet-system-ui.service` (this program with `--system-ui`) draws the menu on the kernel's overlay plane (`/dev/gizlet-osd`) together with the volume capsule. On a card whose kernel overlay only fits the capsule (448×128, before this release), there is no menu: FN ends the app as before, and nothing can go to the background. Older base systems start the same service as `--volume-keys DEVICE`. It starts with the Launcher release the boot selected; after a system update, the newer Launcher's first start restarts it to run that release. [System UI](crates/system-ui/src/) · [Protocols](crates/session/src/system_ui/)

## Background audio

An app that declares `background = ["audio"]` in its `gizlet.toml` (copied into `manifest.json`) can keep playing after the player leaves it: **Go Home and Keep Playing** in the system menu sends the app `background`, and once it answers `background ok` the Launcher comes back while the app's process keeps running, without the screen and without input. Runtime 1's raylib and flutter-pi do that part for the app. Opening the app again, from the Home dock's Now Playing button, its tile or `gizlet start ID`, brings the same process back (`foreground`, `foreground ok`) with everything as it was.

- One app at a time is in the background; sending another ends the first.
- An app that does not answer within two seconds is ended.
- Paused or stopped in the background for 10 minutes, it is ended.
- Before an app whose manifest says `"memory_tier": "heavy"` starts, the app in the background is ended.
- Switching profiles ends it; kids mode has no background audio.
- Its OOM score is 900, so the kernel ends it first when memory runs out.
- While something plays, the device does not sleep: idle and the power key turn the screen off instead, and the volume keys keep working (gizlet-power's `playing` lease).
- Unplugging headphones or losing the Bluetooth speaker pauses what plays; starting another player pauses the one before (as iOS interrupts).
- Media keys (a wired headset's button, a keyboard's play and skip keys) and Bluetooth headphones' and car stereos' buttons control what plays. For Bluetooth, the service registers a player with BlueZ on every adapter (`org.bluez.Media1.RegisterPlayer`), which also shows those devices the title, artist and state. [AVRCP](crates/session/src/system_ui/avrcp.rs)

Every app runs in a systemd scope of its own, `gizlet-app-<id>.scope`, which `gizlet run` creates with `systemd-run`; that is how the app outlives its supervisor and how the service knows which app a connection is. Store services can report a session too and show in Now Playing, but are never sent to the background.

### For app authors

Apps talk to the service on `/run/gizlet/app.sock` through their framework: Runtime 1's raylib exports the C API in `include/gizlet_app.h`, rayui wraps it as `rayui::media`, and flutter_gizlet has `GizletMediaSession`. The protocol, for other programs, is lines of UTF-8 text of at most 1 KiB; either side ignores lines it does not know:

| App → system | |
| --- | --- |
| `commands play pause next previous seek skipto stop` | The commands it accepts |
| `title`, `artist`, `album` *text* | What plays |
| `art` *path* | An absolute PNG or JPEG path |
| `duration` *seconds* | `0` for a live stream; `duration` alone when the length is not known, which clears the last one |
| `list-begin` *heading*, `list-item` *title*⇥*subtitle*, `list-end` | A list for the Now Playing page, at most 200 items |
| `current` *n* | The list item that plays, `-1` for none |
| `state playing\|paused\|stopped` [*seconds*] | The first `state` starts the session |
| `background ok`, `foreground ok` | Answers, within two seconds |
| `end` | Ends the session |

| System → app | |
| --- | --- |
| `focus off`, `focus on` | The system menu opened or closed over it |
| `background`, `foreground` | Give up or take back the screen |
| `play`, `pause`, `next`, `previous`, `stop`, `seek` *seconds*, `skipto` *n* | Media commands |
| `volume` *0.00–1.00* | Its music volume: multiply every sound it plays by it |
| `output` | Sound goes elsewhere now: open the audio device again |
| `other-audio on\|off` | Another app or service plays |

The service knows a connection by its cgroup. Sound mixes natively across all applications (onboard speaker/headphones, USB DACs, Bluetooth A2DP/LE Audio, and AirPlay Cast) inside the system-wide PipeWire graph without restarting running games (see the board's README). [Sessions](crates/session/src/system_ui/sessions.rs) · [Supervisor](crates/session/src/supervise.rs)

## Background downloads

Each native or runner app owns `/data/device/shared/<app-id>/` (0700). Public media can use this directory across profiles. Updates, uninstall and profile deletion leave it intact. Keep personal information in the profile. The Storage page lists shared content including that of removed apps. Confirming a clear cancels the app's shared downloads and removes the shared data across profiles. Personal saves remain. Administrators can use `gizlet shared usage [ID] --json` and `gizlet shared clear ID --yes`.

Apps can use `gizlet shared migrate PATH --json` for a public directory within their current save. The broker resolves the physical profile on `/data` so it can rename across the bind mount boundary. It moves to the same relative path in the shared folder when absent. When the destination already exists, the response's `import` gives the relative location of the old directory to merge. Retry after interruption. A null `import` needs no merge.

`gizlet download capabilities --json` reports protocol version 1 on the handheld. Submit a manifest via `gizlet download submit - --json` on stdin. The [broker](crates/session/src/broker.rs) supplies the app identity and restricts status, list, watch and cancel to that app's visible jobs. The worker socket `/run/gizlet-downloads.sock` and `/data/device/downloads/` are root-only. The [queue](crates/packages/src/downloads/queue.rs) persists a job and manifest before acknowledging its `job_id`. It deduplicates unfinished requests by app, scope, key and, for personal downloads, submitting profile. `gizlet service boot` resumes unfinished jobs. The systemd socket activates a single low-priority worker that exits after 30 seconds idle.

A manifest contains `dedup_key`, `label`, `scope` (`shared` by default or `save`), relative `dest` and `kind`. A `file` provides `url` (HTTPS), `size` and `sha256`. A `bundle` provides `files` with these fields plus `name`, and optionally a `stamp` with `name` and string `content`. An `archive` uses `format` of `tar.gz`, an optional `pack` source, and `items` with `dir`, `files` and optional `stamp` for each verified unit. See [validation and limits](crates/packages/src/downloads/engine/spec.rs). Individual URLs repair missing units. The [worker](crates/packages/src/downloads/engine.rs) stages on the data partition, verifies contents and publishes complete files or directories. The FN menu shows progress and allows cancellation. The background power lease allows screen-off transfers within the existing low battery policy.

Read `gizlet download watch --json` on a background thread for one snapshot per line. `list --json` gives a single snapshot with `active`, `waiting`, `history` and `recent_failures`. Read `status ID --json` for one job or `cancel ID` to stop it. Completed items survive cancellation. Use a local downloader on older releases.

## Printing

Gizlet OS prints to printers on the local network that support IPP Everywhere or AirPrint, without drivers. Printing lives in the Launcher's CLI and Gizlet runtime 1, so a system update brings it. [Printing](crates/print/src/lib.rs) · [Queue](crates/print/src/spool.rs)

### Settings → Printers

- **Printers** lists the printers added and what each reports: Ready, Printing, Offline, Out of paper, Paper jam, Cover open, or Out of ink or toner. Select one to print a test page, make it this profile's default printer or remove it. Removing a printer cancels its waiting jobs.
- **Default paper** sets this profile's paper: A4, Letter, A5, B5 (JIS), Legal or 4×6 in photo. Press Left or Right, or A, to change it.
- **Print queue** shows the jobs not yet finished and the last three that did. Select a waiting or printing job to cancel it.
- **Nearby printers** lists the printers that answer a multicast DNS search for `_ipp._tcp` and `_ipps._tcp` on every network interface. Select one to add it. **Search again** repeats the search. **Add by address** takes an `ipp://` or `ipps://` address, such as `ipp://192.168.1.20/ipp/print`, for a printer that does not announce itself.

Adding a printer asks it for its attributes, which must offer PDF, PWG raster (IPP Everywhere) or Apple raster (AirPrint). An encrypted `ipps://` address is preferred, then the printer's `.local` name, then its IPv4 address. Printers sign their own certificates, so the connection is encrypted without checking the certificate. The first printer added becomes the default of a profile without one. Without a default, a profile prints to the printer added first, so a child profile, which cannot open Settings, can always print.

### Printing from apps

Apps print a PDF with `gizlet print submit`. The job takes the current profile's default printer and paper unless the app names others, and the app's `GIZLET_APP_ID` is recorded with it. Kids mode allows printing; each app decides when to offer it. Add `--json` to any listing for a machine-readable answer. [Commands](crates/print/src/cli.rs) · [Example app](../examples/print-worksheet)

| Command | Does |
| --- | --- |
| `gizlet print submit FILE.pdf\|- [OPTIONS] [--wait] [--json]` | Queues a PDF of up to 64 MB and prints the job's ID. `--printer NAME`, `--title TEXT`, `--copies 1-99`, `--media` (a PWG name such as `iso_a4_210x297mm`, or `A4`), `--sides one-sided\|two-sided-long-edge\|two-sided-short-edge`, `--color color\|monochrome` and `--quality draft\|normal\|high`. `--wait` returns when the job ends and fails unless it printed |
| `gizlet print status JOB [--json]` | The job's state (`pending`, `processing`, `completed`, `canceled` or `aborted`), pages prepared, the printer's job ID and, while unfinished, `status`: `ready`, `printing`, `offline`, `out-of-paper`, `jam`, `door-open`, `out-of-ink` or `stopped` |
| `gizlet print jobs [--all] [--json]` | The jobs not finished, or the 20 most recent too |
| `gizlet print cancel JOB` | Cancels a job: at once while it waits, and on the printer too once it has it |
| `gizlet print printers [--json]` | The printers added, with their state and the default |
| `gizlet print discover [--json]` | Searches the network for printers |
| `gizlet print add NAME\|URI [--name NAME]` | Adds a printer found nearby by its name, or at an address |
| `gizlet print remove PRINTER` | Removes a printer and cancels its jobs |
| `gizlet print default [PRINTER]`, `gizlet print paper [MEDIA]` | Shows or sets this profile's default printer or paper |
| `gizlet print test-page [PRINTER] [--wait]` | Prints the test page |

### How jobs print

The printers belong to the device, like Wi-Fi networks, and the defaults to the profile:

| Path | Holds |
| --- | --- |
| `/data/device/print/printers.json` | The printers added, with what each said it supports |
| `/data/device/print/jobs/<id>.json` | A job: printer, options, state, reasons, pages, and how long it took |
| `/data/device/print/jobs/<id>.pdf` | Its document until it prints, is canceled or fails |
| `/run/gizlet/profile/print.ini` | The profile's default printer and paper |

A job starts a worker, `gizlet print worker`, which systemd runs as a transient `gizlet-print-*` unit, so printing goes on while an app has the screen. The worker sends one job at a time and stops after 20 seconds with nothing to do. A printer that reads PDF gets the document as it is. Otherwise PDFium, from runtime 1, draws each page at the printer's resolution nearest above 300 dpi, 256 rows at a time, in color or gray as the printer and the job allow. The pages go out as PWG raster or Apple raster, turned for the back of the sheet as the printer asks when printing on both sides. Pages are shrunk to fit the paper and centered, never enlarged, and a landscape page turns.

After sending a job, the worker asks the printer about it every two seconds and records the printer's state reasons on it, so an app or Settings sees an empty tray, a jam or an open cover while the job waits. A printer that does not answer leaves the job waiting as offline; it is tried every 15 seconds until the printer has not answered for an hour. A job whose answer is lost after the printer has received all of it is not sent again blindly: each job goes out with its own `requesting-user-name`, and the worker looks for it in the printer's job list first. If the printer does not list the job, it may still have printed it and forgotten it, so the job is never sent again on a guess: it ends with a message to check the printer and print again, or as canceled if it was being canceled. The IPP version a printer answers, 2.0 or 1.1, is kept with it and used for every request. Jobs go on after a restart: at boot `gizlet service boot`, and the Launcher when it starts, start a worker for unfinished jobs, and a job the printer had already accepted is followed there rather than sent again. Canceling a job the printer has sends Cancel-Job, again on each check until the printer confirms; if the printer has finished it already, the job ends as the printer reports. A job ends as failed, with a message to check the printer, when the printer keeps it unfinished for a day or stops answering for an hour after accepting it. Each finished job records the seconds until the printer had it (`sent_after`) and until it finished (`done_after`), and the worker's peak memory (`worker_peak_kib`).

On a computer the queue is under the launcher's data folder, and the worker runs as a child process of its own. Set `GIZLET_PDFIUM` to a PDFium library, such as one from [pdfium-binaries](https://github.com/bblanchon/pdfium-binaries), to print to raster printers.

## Updating the Launcher and CLI

On an OTA-capable card, open **Settings → System → System updates**. It shows the running Runtime's content-derived ID (`r1-<8hex>`, or a legacy release tag on older images) and the Launcher and CLI bundle's release tag. An artifact without metadata shows **Unknown**. When a release does not change Runtime 1, its Runtime SquashFS keeps the same SHA-256 and OTA downloads only the Launcher, hard-linking the installed Runtime locally. Check for updates and choose **Download in background**. The download and verification continue while you play an app or leave the Launcher. Return to System updates to see progress or cancel before staging starts. The update does not restart the device. Once it is ready, choose **Restart to finish the update** to start the new Runtime and Launcher with its CLI together. The system keeps the previous working pair until the new Launcher draws its first frame. A failed or interrupted trial restores the previous pair and shows the rolled-back release in Settings.

Stable releases also include signed A/B base-system updates (`Image`, `boot.scr`, `dtbs.tar`, and `rootfs.sqfs` keyed by content-derived `os-base-id`, `b1-<8hex>`). When a release changes the base system, OTA stages the inactive bank on `GIZLETBOOT` (`Image`/`slot_a` or `slot_b`) and `/data/device/os/slot_{a,b}/rootfs.sqfs`, leaving U-Boot/SPL and partition 2 untouched; an embedded initramfs mounts the active slot and falls back automatically via a try-once U-Boot flag if the new system fails to start. When `os-base-id` is unchanged (Launcher-only releases), OTA skips the base-system download completely. With a custom `boot.ini`, the update trial waits until the default Launcher entry runs.

Use `gizlet system ota status`, `gizlet system ota check`, and `gizlet system ota install TAG` for the same flow over SSH. The status command also shows the running Runtime image's SHA-256, active OS base ID/slot, and the system update channel.

### System update channel

**Settings → System → System updates → System update channel** chooses which release stream system update checks fetch for the whole device: **Stable** (`vX.Y.Z` releases) or **Dev** (also the `vX.Y.Z-dev.N` development releases that gizlet/os publishes on every merge to main). It does not change any gizlet's [update channel](#update-channels). The setting lives in `/data/device/settings/system-channel` (`stable` or `dev`; stable when missing). On dev, the update check asks gizlet.io for `/api/v1/os/releases/latest?channel=dev`, the higher of the newest stable and development releases. A development release carries full per-SoC card images and whole-system A/B OS updates, signed with the same key and installed the same way. The Launcher row shows full versions such as `v0.4.59-dev.7`, while the Runtime row shows its content ID (`r1-<8hex>`), which stays unchanged across stable and dev releases whenever Runtime 1 has not changed.

Only cards with `/usr/lib/gizlet/features/system-channel` expose the channel setting in Settings. Versions order as SemVer does: `0.4.59-dev.2` comes after `0.4.58` and before `0.4.59`.

- The active system rolls purely between two generations (`current` and `previous`, and A/B OS slots `a` and `b`) regardless of channel: changing the channel never downgrades or rewrites the installed system locally on reboot.
- Switching back to **Stable** while running a development release immediately rechecks the stable stream and offers the latest compatible stable release so you can roll onto it via the standard OTA / A/B slot update (skipping the OS-base download automatically when `os-base-id` is unchanged).
- OTA keeps the `current` and `previous` generations. A release that starts its Launcher is marked `confirmed` in its directory under `/data/device/ota`; a rolled-back one is not.

`gizlet system ota channel` shows the channel and `gizlet system ota channel stable|dev` sets it. Setting it here or in Settings also writes [`device/info.json`](#changes-from-a-computer) again, so a card taken to a computer before the next boot shows the desktop the new channel.

### Manual Launcher bundles

A Launcher release contains the UI, its start script, and `bin/cli`. On boot, Gizlet OS picks the highest complete, compatible release under `/data/device/launcher-releases` (`MAJOR.MINOR.PATCH` or `MAJOR.MINOR.PATCH-dev.N`), or the factory release from the read-only rootfs when that is newer. The selection lasts for that boot. A custom `boot.ini` still controls the boot entry. `gizlet` uses the selected CLI in either case.

Build both card binaries and use an OpenSSH release signing key to pack them:

```sh
bazel build --config=rk3326 //launcher:gizlet-launcher //launcher:gizlet-cli
./launcher/pack_release.sh 0.2.0 /path/to/signing-key bazel-bin/launcher/gizlet-launcher bazel-bin/launcher/gizlet-cli gizlet-launcher-0.2.0.gizlet
```

Release images include the official Launcher signing public key. To use a different signing key, put a line of the form `launcher namespaces="gizlet-launcher" ssh-ed25519 KEY` in `/data/device/settings/allowed_signers`, replacing `ssh-ed25519 KEY` with the release public key's type and value. This file takes precedence over the built-in key.

Copy the signed `.gizlet` file to the device with `scp` and pass its path to `gizlet update`. For an over-the-air update, publish the same bundle at an HTTPS URL and pass that URL instead:

```sh
gizlet update /home/gizlet-launcher-0.2.0.gizlet
```

The installer verifies the signature and architecture and runtime requirements, then publishes the complete release with a rename. For versioned `https://gizlet.cc/assets/releases/...` URLs, `gizlet update` sends `X-Gizlet-Download-Redirect: 1` and follows one validated HTTP 307 redirect to `https://dl.gizway.com` without forwarding the opt-in header. Restart to use the newest release. The system keeps the three most recent complete releases and the running release until the next boot if needed. Apps, profiles and settings live outside these releases.

## Where new code goes

The Launcher is 16 crates in layers. This one, `src/`, is the interface; the others are in `crates/`. A crate uses only the layers below its own, and the crates of one layer do not use each other:

| Layer | Crates |
| --- | --- |
| The programs | the interface, `src/` |
| Commands and the menu above apps | [cli](crates/cli/src/lib.rs) · [system-ui](crates/system-ui/src/lib.rs) |
| Wi-Fi Access | [remote](crates/remote/src/lib.rs) |
| Running apps | [session](crates/session/src/lib.rs) |
| Features | [ai](crates/ai/src/lib.rs) · [cast](crates/cast/src/lib.rs) · [controllers](crates/controllers/src/lib.rs) · [diagnostics](crates/diagnostics/src/lib.rs) · [print](crates/print/src/lib.rs) · [screenshots](crates/screenshots/src/lib.rs) · [usb-link](crates/usb-link/src/lib.rs) |
| Packages and storage | [packages](crates/packages/src/lib.rs) |
| The gizlet.io account | [account](crates/account/src/lib.rs) |
| Hardware | [device](crates/device/src/lib.rs) |
| What everything stands on | [base](crates/base/src/lib.rs) |

| What you add | Where it goes |
| --- | --- |
| A page, a picture, a text | `src/` |
| A command | `crates/cli` |
| Something in the FN menu | `crates/system-ui` |
| Something on Wi-Fi Access's web page or in its API | `crates/remote` |
| How apps start and end, what a running app may ask root for | `crates/session` |
| A new feature, as casting and printing are | A crate of its own in `crates/`, which uses no other feature |
| Installing, the Store, downloads, updates, storage | `crates/packages` |
| Signing in to gizlet.io | `crates/account` |
| Sound, the screen, lights, USB, Bluetooth | `crates/device` |
| Paths, settings, users, the network | `crates/base` |
| What two features need | Down: `crates/device` when it touches hardware, `crates/base` otherwise |

When a crate needs something from above it, do not add that crate to its `Cargo.toml`. Move the shared part down, as [cast_status.rs](crates/device/src/cast_status.rs) is out of the cast so that the volume can ask it, or let the caller pass it in, as [switching profiles](crates/base/src/profiles.rs) gets what stops the services. [layers.rs](tests/layers.rs) runs with the Launcher's tests and fails when a crate uses one it may not.

A new crate needs its `Cargo.toml` with the `gizlet-os` feature passed on, `gizlet_base::same_target!();` in its `lib.rs`, its name in the `[workspace.dependencies]` and `gizlet-os` of [Cargo.toml](Cargo.toml), and a place in `layers.rs` and in the table above.

## Running on a computer

```sh
cd launcher
GIZLET_FAKE_DEVICES=1 cargo run --release
```

Apps installed into the launcher's data folder (`GIZLET_PREFIX` to choose another) appear in Apps; its `profiles/` holds the profiles, the first made at the first start. `GIZLET_TARGET=aarch64-unknown-linux-gnu` lets a Mac install a handheld package to see its tile.

Keys follow [gizlet-device-input](https://github.com/gizlet/device-input): arrows or WASD (D-pad), Space / Enter / K (A), Backspace / J (B), I (X), U (Y), Q / E (L1 / R1), Z / C (L2 / R2), O (Select), P (Start), R / F (right stick up / down), overridable with `GIZLET_INPUT_CONFIG`. `GIZLET_WINDOW=640x480` sets the window size, `GIZLET_WELCOME=1` previews the first-boot language picker and welcome animation, `GIZLET_FAKE_DEVICES=1` simulates the battery, backlight, volume, Wi-Fi and ssh, and `GIZLET_SCRIPT` drives it from a script (see [script.rs](src/script.rs)). Set `GIZLET_FONT_DIR` to a Runtime's `share/fonts` to draw with Gizlet Sans as on the card.

The first build fetches rayui and gizlet-device-input from GitHub at the release tags in [Cargo.toml](Cargo.toml); the other crates come from crates.io. `cargo test --workspace -- --test-threads=1` runs the tests of every crate.

## Input resolution for engine ports

Engine ports whose launch scripts run on the host before `pivot_root` or `chroot` (such as RetroArch, PPSSPP, and SuperTux) can query the resolved input mapping through `/usr/bin/gizlet input resolve` without needing `jq` or `python`. It delegates directly to `gizlet_device_input::InputConfig::load()`, applying `GIZLET_INPUT_CONFIG` and `GIZLET_SWAP_AB` with the exact same rules as `rayui` and `gizlet-device-input`. [Input resolve](crates/device/src/input_resolve.rs)

- `gizlet input resolve` / `gizlet input resolve --json` prints a pretty JSON object following the `gizlet/device-input` v1 schema (`version`, `keyboard`, `gamepad`, `sticks`) plus `from_file` (boolean) and `swap_ab` (boolean, true when the resolved gamepad maps `a` to `south` without `east` and `b` to `east` without `south`).
- `gizlet input resolve --sh` prints POSIX-shell-safe `KEY=VALUE` assignments (no quotes or shell metacharacters, safe for both `eval "$(gizlet input resolve --sh)"` and `awk -F=`):
  - `GIZLET_INPUT_VERSION=1`
  - `GIZLET_INPUT_FROM_FILE=0|1`
  - `GIZLET_SWAP_AB_RESOLVED=0|1`
  - `GIZLET_GAMEPAD_<BUTTON>=<pos>[,<pos>...]` for every Gizlet button (`UP`, `DOWN`, `LEFT`, `RIGHT`, `A`, `B`, `X`, `Y`, `L1`, `R1`, `L2`, `R2`, `SELECT`, `START`, `L3`, `R3`), empty when unbound
  - `GIZLET_KEYBOARD_<TARGET>=<key>[,<key>...]` for all 24 targets (`UP`..`R3`, `LEFT_STICK_UP`..`RIGHT_STICK_RIGHT`), empty when unbound
  - `GIZLET_DEADZONE_LEFT=<0..0.9>`, `GIZLET_DEADZONE_RIGHT=<0..0.9>`

## Drawing and controls

The Launcher draws pages with [rayui](https://github.com/gizlet/rayui)'s `Painter`. rayui provides drawing in logical units, text measuring, fitting, wrapping and clipping, font atlases, vector icons and Gizlet Sans's Phosphor icons, dark and light color schemes, off-thread interface sounds, and controls through [gizlet-device-input](https://github.com/gizlet/device-input), including the handheld's evdev devices and `GIZLET_INPUT_CONFIG` / A/B swap resolution. The Launcher keeps its page layouts, its kids-mode colors ([theme.rs](src/theme.rs)), and its button actions with their auto-repeat ([input.rs](src/input.rs)), which it builds from rayui's `Controls::read_raw` so the button test shows every Gizlet button as computed by `gizlet-device-input`.

## Custom launcher music and sounds

On 4-partition cards, `GIZLETDATA/shared/launcher/` (`/media/tf1/shared/launcher/`, or `GIZLET_LAUNCHER_AUDIO_DIR` for desktop testing) lets users override the Launcher's background music and 11 interface sounds (`move`, `confirm`, `back`, `open`, `close`, `on`, `off`, `edge`, `tab`, `volume`, `launch`) with `.wav`, `.ogg`, or `.mp3` files (`bgm.{mp3,ogg,wav}` for a single looping track, `bgm/` for an alphabetical playlist of up to 64 tracks, and `sfx/<cue>.{wav,ogg,mp3}` or root `<cue>.{wav,ogg,mp3}` for per-cue SFX). Any missing, unreadable, oversized (BGM > 24 MiB, SFX > 1 MiB), or long (SFX > 3 s) file falls back cleanly to the built-in BGM or synthesizer. Both `gizlet-mount-data` (at boot) and the Launcher (at startup after OTA updates) ensure `shared/launcher/` exists and create or force-update only `shared/launcher/README.md`, leaving all other user files untouched. [Custom audio](src/custom_audio.rs) · [Managed README](assets/launcher-readme.md)

## On-device compatibility test

`gizlet test auto` or `gizlet test manual` starts the Launcher compatibility run (`gizlet test` defaults to `auto`). The same two choices are available under Settings → System → Hardware Diagnostics. The automatic phase navigates the visible Launcher modules and Settings categories, records page and focus actions, starts the system diagnostic report, and records real presented-frame intervals, average FPS, p95/p99/max interval, slow-frame counts, loop time and draw time. Manual items accept normal, abnormal, or skip. A host can record a manual verdict with `gizlet test --verdict normal|abnormal|skip`. On the handheld, `Start` records normal, `Select` records abnormal, and `L2` records skip. The ordinary A/X/Y test controls remain available.

The resumable state is under `device/diagnostics/compat-test/state.json`. Each run starts a fresh `device/diagnostics/compat-test/compatibility-test.log` and mirrors it to `GIZLETBOOT/diagnostics/compatibility-test.log`, including device and software metadata, actions, expected and actual results, durations, and frame summaries. Stop the test with `gizlet test --cancel` before removing the card.

## Building for the card

```sh
bazel build --config=rk3326 //launcher:gizlet-launcher //launcher:gizlet-cli
```

The build VM has no network, so Bazel vendors every crate of [Cargo.lock](Cargo.lock) first: crates.io packages by their checksums, and git crates (`rayui`, `gizlet-device-input`) from GitHub's archives of their locked commits, whose SHA-256s are pinned in [repositories.bzl](../devops/bazel/cargo/repositories.bzl). When moving to another tag, update `Cargo.toml` and `Cargo.lock`, then those commits and hashes. Cargo builds with `--offline --locked`.

On the card the launcher draws with OpenGL ES 3.0 through Gizlet runtime 1's raylib and Mesa: Panfrost on the R36S's GPU, llvmpipe on the CPU where there is no GPU driver. It links the runtime's `libraylib.so` (`//runtime:raylib`, built from the same vendored raylib-sys sources as its bindings), and [start.sh](start.sh), installed as its boot entry, hands the screen to `gizlet session`, which runs it through the runtime's `gizlet-run`. It draws 60 frames a second while anything moves. Four seconds after the last input the focus stops pulsing and the screen stands still: it is drawn again only for input, a device report or the clock, about once a second, so an idle launcher leaves the CPU and GPU asleep. On the R36S this cut the idle draw from about 790 to 530 mA. The device report runs helpers (`amixer`, `pw-dump`, `gizlet-usb-mode`, `systemctl`) every 4 s: it spawns them without forking the Launcher (forking a process this size stalled a frame 10–20 ms each time), and while the controls are used or the screen eases it waits for a still second, for at most 8 s. [Build](build_card.sh) · [Runtime](../runtime/README.md)

## Fonts

On Gizlet OS the Launcher uses the Runtime's [Gizlet Sans](../runtime/README.md#shared-fonts) for all text, and its Phosphor icons on the home screen's buttons. Desktop builds and older Runtime generations use the Space Grotesk, Inter, and Droid Sans Fallback fonts that rayui bundles, with vector icons. Their licenses come from rayui's [fonts](https://github.com/gizlet/rayui/tree/main/fonts) directory of the locked release and are installed under `/usr/share/licenses/gizlet-launcher`.
