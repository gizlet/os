"""Pinned libjpeg-turbo source for Runtime 1's JPEG 8 ABI."""

load("//third_party:pinned_files.bzl", "pinned_files_extension")

libjpeg_turbo = pinned_files_extension(
    name = "libjpeg_turbo",
    files = {
        "libjpeg-turbo-3.1.3.tar.gz": [
            "https://github.com/libjpeg-turbo/libjpeg-turbo/releases/download/3.1.3/libjpeg-turbo-3.1.3.tar.gz",
            "075920b826834ac4ddf97661cc73491047855859affd671d52079c6867c1c6c0",
        ],
    },
    doc = "Provides libjpeg-turbo 3.1.3 for building libjpeg.so.8.",
)
