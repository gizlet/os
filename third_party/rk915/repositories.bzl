"""RK915 SDIO module and matching firmware from the DC35V AURKNIX build."""

load("//third_party:pinned_files.bzl", "pinned_files_extension")

rk915 = pinned_files_extension(
    name = "rk915",
    files = {
        "rk915.tar.gz": [
            "https://codeload.github.com/AveyondFly/rk915/tar.gz/e2fd61651c272aab7bd7e76ba05e5682d7c1d211",
            "5d3ad6fe0a0323e3fc93c6f8a2d6553c23a25288a21a4b73cdfb3557c273848e",
        ],
    },
    doc = "Provides the RK915 SDIO driver and firmware.",
)
