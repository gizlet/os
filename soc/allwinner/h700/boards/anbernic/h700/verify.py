def check(dtb, fdt, check_device_tree):
    compatible = fdt(dtb, "/", "compatible", "s").split()
    assert "allwinner,sun50i-h700" in compatible, f"unexpected compatible: {compatible}"
    model = fdt(dtb, "/", "model")
    assert model.startswith("Anbernic RG"), f"unexpected model: {model}"
    check_device_tree(dtb, {
        "properties": [
            ["/soc/mmc@4020000", "status", "okay"],
            ["/soc/serial@5000000", "status", "okay"],
            ["/soc/gpu@1800000", "status", "okay"],
        ],
    })
