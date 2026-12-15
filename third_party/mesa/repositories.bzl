"""Mesa sources for the optional G31 driver, matching the Zenith OpenGL patches."""

load("//third_party:pinned_files.bzl", "pinned_files_extension")

mesa = pinned_files_extension(
    name = "mesa",
    files = {
        "mesa-26.0.4.tar.xz": [
            "https://archive.mesa3d.org/mesa-26.0.4.tar.xz",
            "6d91541e086f29bb003602d2c81070f2be4c0693a90b181ca91e46fa3953fe78",
        ],
    },
    doc = "Provides the pinned upstream Mesa source archive.",
)
