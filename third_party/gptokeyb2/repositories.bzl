"""Upstream gptokeyb2 source archive and bookworm libevdev build inputs."""

load("//third_party:pinned_files.bzl", "pinned_files_extension")

gptokeyb2 = pinned_files_extension(
    name = "gptokeyb2",
    files = {
        "gptokeyb2-2026.10.05-1355.tar.gz": [
            "https://github.com/PortsMaster/gptokeyb2/archive/refs/tags/2026.10.05-1355.tar.gz",
            "2e93d3a5ec9d4baf03095a94b46cec688712d433c74eb2eacb34e291c8b2d233",
        ],
        "libevdev-dev_1.13.0+dfsg-1_arm64.deb": [
            "https://snapshot.debian.org/archive/debian/20261120T000000Z/pool/main/libe/libevdev/libevdev-dev_1.13.0+dfsg-1_arm64.deb",
            "f7175b44390c619d9b467c5b669b701af0ec10a0da6ae0f3b2a397a0414ea2c0",
        ],
    },
    doc = "Provides the pinned PortsMaster/gptokeyb2 archive and bookworm libevdev headers for building gptokeyb2 in Gizlet runtime 1.",
)
