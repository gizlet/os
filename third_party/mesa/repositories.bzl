"""Mesa sources for the optional G31 driver and its local patch series."""

load("//third_party:pinned_files.bzl", "pinned_files_extension")

mesa = pinned_files_extension(
    name = "mesa",
    files = {
        "mesa-26.3.2.tar.xz": [
            "https://archive.mesa3d.org/mesa-26.3.2.tar.xz",
            "https://deb.debian.org/debian/pool/main/m/mesa/mesa_26.3.2.orig.tar.xz",
            "a517285df253e605b5f5cb3ed600c2b2d44540e32ce46aa118d244bec89b103d",
        ],
    },
    doc = "Provides the pinned upstream Mesa source archive.",
)
