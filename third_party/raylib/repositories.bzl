"""Upstream raylib release archives from GitHub."""

load("//third_party:pinned_files.bzl", "pinned_files_extension")

raylib = pinned_files_extension(
    name = "raylib",
    files = {
        "raylib-6.0.tar.gz": [
            "https://codeload.github.com/raysan5/raylib/tar.gz/dbc56a87da87d973a9c5baa4e7438a9d20121d28",
            "81b06ce7c19cf3b634b0271c23c361ba6ad8bf45fb8b036abbfeb4260ec1e126",
        ],
        "raylib-6.2.tar.gz": [
            "https://codeload.github.com/raysan5/raylib/tar.gz/02566453880e06bec97f5b8160fa6fe1e98397ca",
            "46d2b8ab1960480d197d84e6d01620c1d920603c2970169c8964d5e6f7a1085a",
        ],
    },
    doc = "Provides the pinned raylib 6.0 and 6.2 source archives for Gizlet runtime 1.",
)
