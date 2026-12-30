"""Reading a board's compiled device tree.

The card tests call check(dtb, fdt, check_device_tree) in every board's
verify.py. A DeviceTree made from the three saves the boards from repeating
how to look a property up.
"""

import hashlib
import subprocess


class DeviceTree:
    def __init__(self, dtb, fdt, check_device_tree):
        self._dtb, self._fdt, self._check = dtb, fdt, check_device_tree

    def read(self, node, prop, *kind):
        """The property as `fdtget [-t KIND]` prints it. The check fails when there is none."""
        return self._fdt(self._dtb, node, prop, *kind)

    def lines(self, node, prop):
        """The strings of a property that holds several, spaces and all."""
        encoded = self.read(node, prop, "bx")
        return bytes(int(part, 16) for part in encoded.split()).rstrip(b"\0").decode().split("\0")

    def has(self, properties=(), links=()):
        """Asserts [node, property, value] and [node, property, node it points at] rows."""
        self._check(self._dtb, {"properties": properties, "links": links})

    def gpios(self, *rows):
        """Asserts (node, property, node of the GPIO controller, pin, flags) rows."""
        for node, prop, controller, pin, flags in rows:
            expected = f"{self.read(controller, 'phandle', 'u')} {pin} {flags}"
            assert self.read(node, prop, "u") == expected, f"{node} {prop}"

    def absent(self, node, *props):
        """Asserts that NODE has none of PROPS."""
        for prop in props:
            try:
                self.read(node, prop)
            except subprocess.CalledProcessError:
                continue
            raise AssertionError(f"{prop} must be absent on {node}")


def init_sha256(lines):
    """SHA-256 of the DSI packets that the `I seq=` lines of a panel_description send, with their order and waits."""
    packets = bytearray()
    for line in lines:
        assert line.startswith("I seq="), line
        command, *delay = line.removeprefix("I seq=").split()
        data = bytes.fromhex(command)
        assert len(data) >= 1
        assert not delay or (len(delay) == 1 and delay[0].startswith("wait="))
        wait_ms = int(delay[0].removeprefix("wait="), 16) if delay else 0
        packet_type = 0x05 if len(data) == 1 else (0x15 if len(data) == 2 else 0x39)
        packets.extend((packet_type, wait_ms, len(data)))
        packets.extend(data)
    return hashlib.sha256(packets).hexdigest()
