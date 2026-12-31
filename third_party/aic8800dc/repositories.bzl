"""AIC8800DC USB modules and firmware for the system kernel."""

load("//third_party:pinned_files.bzl", "pinned_files_extension")

aic8800dc = pinned_files_extension(
    name = "aic8800dc",
    files = {
        "aic8800dc.tar.gz": [
            "https://codeload.github.com/Kiborgik/aic8800dc-linux-patched/tar.gz/adc20ed1a28434405acb7aefb4c4fb59d93cebef",
            "5425d6550ba55d05191d63e0ee865123a766d4ac853c5124f1f43af64112664e",
        ],
    },
    doc = "Provides the USB driver and its matching DC firmware.",
)
