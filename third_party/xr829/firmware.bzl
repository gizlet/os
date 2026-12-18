"""Pinned XRadio XR829 Wi-Fi and Bluetooth firmware from REG-Linux/xr829-firmware."""

XR829_FIRMWARE_COMMIT = "80e875647411243947910340a4c01857c3b6ee89"

XR829_FIRMWARE_SHA256 = {
    "boot_xr829.bin": "4912ad59f8fcdadba8c10f2ace82f5dce3a4ac37d5e03e5cb814656ce53efff5",
    "fw_xr829.bin": "f702cd028538830b8c197c90efd76f6de278a04caec8d626d6625d32ab0669e4",
    "fw_xr829_bt.bin": "88d689db801445300a0c3435e07b113824e5f6d6ad9ec75e16e546cff450a7f6",
    "sdd_xr829.bin": "a504e3517d45b70404495c6a810fd04231a5d70143d9efac9ffd3de4caf14cdd",
}

XR829_FIRMWARE_LICENSE_SHA256 = "919a29ce9724b01d30b94f703ff8068ec9ce4aa20cbf5238e9b2007548b7c996"

XR829_FIRMWARE_FILES = {
    "@xr829//:" + name: "usr/lib/firmware/xr829/" + name
    for name in XR829_FIRMWARE_SHA256
}

XR829_LICENSE_FILES = {
    "@xr829//:LICENSE.xr829-firmware": "usr/share/licenses/xr829-firmware/LICENSE",
}

XR829_LICENSE_NAMES = ["xr829-firmware/LICENSE"]
