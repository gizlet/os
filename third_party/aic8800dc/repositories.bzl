"""AIC8800DC USB modules and firmware for the system kernel."""

load("//third_party:pinned_files.bzl", "pinned_files_extension")

aic8800dc = pinned_files_extension(
    name = "aic8800dc",
    files = {
        "aic8800dc.tar.gz": [
            "https://codeload.github.com/Kiborgik/aic8800dc-linux-patched/tar.gz/ca66fbd2843b9c3f306a98ddc94ef17bd581cd27",
            "898929d3d0e37ba25dd157b1dd90e5a64b0554a60f40560109b5af5fe5f05738",
        ],
    },
    doc = "Provides the USB driver and its matching DC firmware.",
)
