"""Mesa sources for the G31 driver and its local patch series."""

load("//third_party:pinned_files.bzl", "pinned_files_extension")

mesa = pinned_files_extension(
    name = "mesa",
    files = {
        # Trixie provides 1.44. Mesa 26.3 requires at least 1.49. This
        # architecture-independent package contains protocol XML and pkg-config data.
        "wayland-protocols.deb": [
            "https://deb.debian.org/debian/pool/main/w/wayland-protocols/wayland-protocols_1.50-1_all.deb",
            "https://snapshot.debian.org/archive/debian/20261208T000000Z/pool/main/w/wayland-protocols/wayland-protocols_1.50-1_all.deb",
            "ea24430b820a4563a7879428d1cdd57afec5f5da13dbde743649d199e9559dbf",
        ],
        "mesa-26.3.2.tar.xz": [
            "https://archive.mesa3d.org/mesa-26.3.2.tar.xz",
            "https://deb.debian.org/debian/pool/main/m/mesa/mesa_26.3.2.orig.tar.xz",
            "a517285df253e605b5f5cb3ed600c2b2d44540e32ce46aa118d244bec89b103d",
        ],
    },
    doc = "Provides the pinned upstream Mesa source archive.",
)
