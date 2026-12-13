def check(dtb, fdt, check_device_tree):
    compatible = fdt(dtb, "/", "compatible", "s").split()
    assert "trimui,brick-pro" in compatible, f"unexpected compatible: {compatible}"
    assert "allwinner,sun50i-a133" in compatible, f"unexpected compatible: {compatible}"
    assert fdt(dtb, "/", "model") == "TRIMUI Brick Pro"
    gpu_compat = fdt(dtb, "/soc/gpu@1800000", "compatible", "s").split()
    assert "img,img-rogue" in gpu_compat, f"unexpected gpu compatible: {gpu_compat}"
    check_device_tree(dtb, {
        "properties": [
            ["/soc/mmc@4020000", "status", "okay"],
            ["/soc/mmc@4021000", "status", "okay"],
            ["/soc/mmc@4022000", "status", "okay"],
            ["/soc/serial@5000000", "status", "okay"],
            ["/soc/usb@5100000", "status", "okay"],
            ["/soc/gpu@1800000", "status", "okay"],
        ],
    })
