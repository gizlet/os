# ESP32-S31 ESP-Hosted USB Firmware

Companion firmware configuration for the out-of-tree `esp32_usb` Linux driver built from [repositories.bzl](../repositories.bzl). When flashed to an ESP32-S31 board, the native USB 2.0 High-Speed OTG port enumerates as `303a:4002` (`ESP-Hosted Wi-Fi Transport`, 480 Mbps) and exposes both Wi-Fi 6 (`wlan0`) and dual-mode Bluetooth BR/EDR + BLE (`hci0`) over a single USB connection.

## Pinned revisions

Keep the firmware source revision matched to the host driver in [repositories.bzl](../repositories.bzl):

- **esp-hosted-linux**: `55c186fb96b003489e204bcb1c760a189d2c0998` (`v1.0.6.0.7`, firmware `NG-1.0.6.0.33`)
- **ESP-IDF**: `v6.1` (`fff9895c82d744c7237be8847347bdd1b07c6643`)
- **Overlay**: [`sdkconfig.gizlet.defaults`](sdkconfig.gizlet.defaults) (keeps UART0 boot console, disables unused OpenThread / 802.15.4 RCP)

## Build

With ESP-IDF `v6.1` sourced (`export.sh`) and `espressif/esp-hosted-linux` checked out at `55c186fb96b003489e204bcb1c760a189d2c0998`:

```sh
cp third_party/esp_hosted/firmware/sdkconfig.gizlet.defaults \
  "$ESP_HOSTED_DIR/esp/esp_driver/network_adapter/"

cd "$ESP_HOSTED_DIR/esp/esp_driver/network_adapter"
SDK_DEFAULTS="sdkconfig.defaults;sdkconfig.defaults.esp32s31;sdkconfig.defaults.esp32s31_usb;sdkconfig.gizlet.defaults"
idf.py --preview -D "SDKCONFIG_DEFAULTS=$SDK_DEFAULTS" set-target esp32s31
idf.py build

cd build
python -m esptool --chip esp32s31 merge-bin -o esp32s31-hosted-usb-wifi-bt.bin @flash_args
```

## Flash

Flash the combined image over the ESP32-S31 USB-Serial/JTAG port (`303a:1001`) or UART0 (`CP2102`). ESP32-S31 requires `--no-stub`:

```sh
esptool --chip esp32s31 -p <port> --no-stub \
  --before default-reset --after hard-reset \
  write-flash --flash-mode dio --flash-freq 80m --flash-size 4MB \
  0x0 esp32s31-hosted-usb-wifi-bt.bin
```

## Hardware wiring (ESP32-S31-DevKitC-1 / WROOM-3)

ESP32-S31 has two independent USB interfaces:

- **USB-Serial/JTAG** (`GPIO33` D-, `GPIO34` D+): wired to the board's `USB` Type-C connector (`303a:1001`), used for flashing and logs.
- **USB 2.0 High-Speed OTG** (dedicated analog `USB_DP` / `USB_DM` pins): broken out to the `DP` and `DM` header pins (`+5V`, `GND`, `DP`, `DM`), used by ESP-Hosted (`303a:4002`).

When wiring an external cable to `+5V`, `GND`, `DP` and `DM`:

- A **USB-A plug** connected through a Type-C OTG adapter works directly with the 4 wires (`+5V`, `GND`, `DP`, `DM`).
- A **USB-C plug** connected directly to a Type-C host port (handheld OTG or Mac) requires pulling the `CC` line down to `GND` through a **5.1 kΩ `Rd` resistor**; leaving `CC` floating prevents the host from enabling VBUS and USB data.
