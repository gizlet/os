def check(dtb, fdt, check_device_tree):
    assert fdt(dtb, "/", "model") == "Example R36 model"
    assert "gameconsole,example-model" in fdt(dtb, "/", "compatible").split()
