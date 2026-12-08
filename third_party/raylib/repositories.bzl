"""Upstream raylib 6.2 release archive from GitHub."""

load("//third_party:pinned_files.bzl", "pinned_files_extension")

raylib = pinned_files_extension(
    name = "raylib",
    files = {
        "raylib-6.2.tar.gz": [
            "https://codeload.github.com/raysan5/raylib/tar.gz/02566453880e06bec97f5b8160fa6fe1e98397ca",
            "46d2b8ab1960480d197d84e6d01620c1d920603c2970169c8964d5e6f7a1085a",
        ],
    },
    doc = "Provides the pinned raylib 6.2 source archive for Gizlet runtime 1.",
)
