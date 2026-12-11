"""Upstream SDL2 2.32.10 release archive from libsdl-org/SDL."""

load("//third_party:pinned_files.bzl", "pinned_files_extension")

sdl2 = pinned_files_extension(
    name = "sdl2",
    files = {
        "SDL2-2.32.10.tar.gz": [
            "https://github.com/libsdl-org/SDL/releases/download/release-2.32.10/SDL2-2.32.10.tar.gz",
            "5f5993c530f084535c65a6879e9b26ad441169b3e25d789d83287040a9ca5165",
        ],
    },
    doc = "Provides the pinned SDL2 2.32.10 source archive for Gizlet runtime 1.",
)
