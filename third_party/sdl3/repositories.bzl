"""Upstream SDL3 3.4.22 release archive from libsdl-org/SDL."""

load("//third_party:pinned_files.bzl", "pinned_files_extension")

sdl3 = pinned_files_extension(
    name = "sdl3",
    files = {
        "SDL3-3.4.22.tar.gz": [
            "https://github.com/libsdl-org/SDL/releases/download/release-3.4.22/SDL3-3.4.22.tar.gz",
            "60311d7eb782ba4db8dcf29c01c25e04071973a464a31dd96016dcdbe3ec9427",
        ],
    },
    doc = "Provides the pinned SDL3 3.4.22 source archive for Gizlet runtime 1.",
)
