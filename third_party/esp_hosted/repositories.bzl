"""ESP-Hosted-Linux USB driver (Wi-Fi + dual-mode Bluetooth) for ESP32-S31."""

load("//third_party:pinned_files.bzl", "pinned_files_extension")

esp_hosted = pinned_files_extension(
    name = "esp_hosted",
    files = {
        "esp-hosted-linux.tar.gz": [
            "https://codeload.github.com/espressif/esp-hosted-linux/tar.gz/55c186fb96b003489e204bcb1c760a189d2c0998",
            "400822086a365e68715b851d87949d7a5abe19992f834e4c3f55fed40cb95b5a",
        ],
    },
    doc = "Provides the out-of-tree esp32_usb kernel module (GPL-2.0-only) for ESP32-S31 USB OTG adapters.",
)
