"""Rockchip firmware from rockchip-linux/rkbin. Files keep their upstream paths."""

load("//third_party:pinned_files.bzl", "pinned_files_extension")

_RAW_RK33 = "https://raw.githubusercontent.com/rockchip-linux/rkbin/74213af1e952c4683d2e35952507133b61394862/"
_RAW_RK35 = "https://raw.githubusercontent.com/rockchip-linux/rkbin/3e288fe814e059dd06833495f845cab04ac20a5c/"

_FILES = {
    "LICENSE": [_RAW_RK33 + "LICENSE", "d2765124a2c24d71aba3cbc6cdd6975a5a297821264eb6c26378a4c16cd16e92"],
    "bin/rk33/rk3326_bl31_v1.34.elf": [_RAW_RK33 + "bin/rk33/rk3326_bl31_v1.34.elf", "387aaee716a6753a9e6dd18c72b27783d125a294f6aa817531a5a6f340f16080"],
    "bin/rk33/rk3326_ddr_333MHz_v2.11.bin": [_RAW_RK33 + "bin/rk33/rk3326_ddr_333MHz_v2.11.bin", "2df577824953bea3584282e7f5118c96620e1348dbc378d50604fe07c70eb3e4"],
    "bin/rk33/rk3326_miniloader_v1.40.bin": [_RAW_RK33 + "bin/rk33/rk3326_miniloader_v1.40.bin", "473aacd5378f356757a71efeb54f4339925db154fbce288df7e3c1177f45bc28"],
    "bin/rk35/rk3566_ddr_1056MHz_v1.26.bin": [_RAW_RK35 + "bin/rk35/rk3566_ddr_1056MHz_v1.26.bin", "9966c21aadf00737ccecc2fad6fe3c902ff26956433029f70dfd759d4f60616a"],
    "bin/rk35/rk3568_bl31_v1.46.elf": [_RAW_RK35 + "bin/rk35/rk3568_bl31_v1.46.elf", "c81ac7e8e1fd727cf7f0db62a9aaea760bde2b270e34d98eb264a264b86df749"],
}

rkbin = pinned_files_extension(
    name = "rkbin",
    files = _FILES,
    doc = "Provides pinned Rockchip rkbin firmware and its license.",
)
