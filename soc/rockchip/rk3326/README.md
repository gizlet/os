# Rockchip RK3326 SoC family

The RK3326 image supports RK3326 / PX30 / PX30S handhelds sharing the Hardkernel legacy U-Boot chain — currently the R36 family: R36S (V30 NV3051D and original Panel 0 ST7703 via MIPI DSI ID probing), R36MAX2, R36S V12 (Clone Type 2 With Amplifier, 8 GB eMMC), G80C / G80CA (Clone Type 2), and R36S V20 (Clone Type 1). They share a single Linux 7.1.2 kernel and select their device tree at boot. [R36S V30](boards/r36/r36s-v30/gizlet-r36s-v30.dts) · [R36MAX2](boards/r36/r36-max2/gizlet-r36max-1024.dts) · [R36S V12](boards/r36/r36s-v12/gizlet-r36s-v12.dts) · [R36 G80CA](boards/r36/r36-g80ca/gizlet-g80c.dts) · [R36S V20](boards/r36/r36s-v20/gizlet-r36s-v20.dts)

Each board profile lives under `boards/<series>/<model>/` and owns its boot identification, device tree, panel profiles, disk rules, and verification assertions. Registering a profile in `boards/registry.bzl` includes it in the single RK3326 TF1 image. [New board template](boards/template/README.md) · [Board registry](boards/registry.bzl)

## Local images and validation

Build `//targets/sd_image/soc/rockchip/rk3326:gizlet-os-rk3326` with `--config=rk3326`:

```sh
bazel build --config=rk3326 //targets/sd_image/soc/rockchip/rk3326:gizlet-os-rk3326
bazel test --config=rk3326 \
  //devops/bazel/soc:runner_test \
  //soc/rockchip/rk3326:storage_test \
  //soc/rockchip/rk3326:diag_parser_test \
  //targets/sd_image/soc/rockchip/rk3326:image_test \
  //targets/sd_image/soc/rockchip/rk3326:rootfs_test
```

Flash or update a spare microSD card with `devops/scripts/flash.sh` or `devops/scripts/flash.ps1`:

```sh
devops/scripts/flash.sh --image gizlet-os-rk3326.img --disk /dev/diskN --update
```

The TF1 layout keeps the existing MBR signature (`0x36335030`), partition start sectors (`32768` / `163840` / `688128`), `GIZLETDATA` UUID (`cef58f4f-a7a3-40ac-9cb3-bd8d89aab65f`), and `boot/update-models` allowlist so existing R36 cards upgrade in place without losing `/data`. [Layout](sdcard.cfg.in) · [Card facts](card.bzl) · [U-Boot script](boot/boot.cmd.in)

## Board guides

- [R36S V30 / ST7703](boards/r36/r36s-v30/README.md)
- [R36MAX2](boards/r36/r36-max2/README.md)
- [R36S V12](boards/r36/r36s-v12/README.md)
- [R36 G80C / G80CA](boards/r36/r36-g80ca/README.md)
- [R36S V20](boards/r36/r36s-v20/README.md)
