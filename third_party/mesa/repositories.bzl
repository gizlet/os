"""Mesa sources for the optional G31 driver, matching Runtime 1."""

load("//third_party:pinned_files.bzl", "pinned_files_extension")

mesa = pinned_files_extension(
    name = "mesa",
    files = {
        "mesa-26.2.8.tar.xz": [
            "https://archive.mesa3d.org/mesa-26.2.8.tar.xz",
            "https://snapshot.debian.org/archive/debian/20261208T000000Z/pool/main/m/mesa/mesa_26.2.8.orig.tar.xz",
            "58878dbad3a4bf7ec29639f5db8e2905631a52169729282a2f2614adf3cecbcf",
        ],
    },
    doc = "Provides the pinned upstream Mesa source archive.",
)
