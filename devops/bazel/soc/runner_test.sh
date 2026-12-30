#!/bin/bash
# Checks the stage runner's input handling with a fake kernel tree: ordered
# patches, replaced device trees, built-in sources, Kconfig checks, and
# destinations it must refuse.
set -euo pipefail
runner=$1
export SOURCE_DATE_EPOCH=1704067200 LC_ALL=C
root=$(mktemp -d "${TEST_TMPDIR:-/tmp}/runner.XXXXXX")
cd "$root"
tab=$'\t'

fail() {
    echo "FAIL: $*" >&2
    exit 1
}

# params FILE ENTRY...: one line per entry, its fields separated by |.
params() {
    local file=$1
    shift
    printf '%s\n' "$@" | tr '|' '\t' > "$file"
}

# expect_failure MESSAGE STAGE PARAMS
expect_failure() {
    local out
    if out=$(sh "$runner" "$2" "$3" 2>&1); then
        fail "$3 succeeded"
    fi
    [[ $out == *"$1"* ]] || fail "$3: expected '$1', got: $out"
}

# A kernel tree whose Image is its version file followed by drivers/Makefile.
mkdir -p src/upstream/arch/arm64/boot/dts/vendor
printf '%s\n' \
    'olddefconfig:' "${tab}@sed -i /CONFIG_DROPPED/d .config" \
    'Image:' "${tab}@cat version drivers/Makefile > arch/arm64/boot/Image; [ ! -f gizlet-initramfs.cpio ] || cat gizlet-initramfs.cpio >> arch/arm64/boot/Image" \
    'vendor/console.dtb:' "${tab}@cp arch/arm64/boot/dts/vendor/console.dts arch/arm64/boot/dts/vendor/console.dtb" \
    'kernelrelease:' "${tab}@echo 7.1.2-test" \
    'modules:' "${tab}"'@test "$$PWD" = /tmp/soc && case "$$KCPPFLAGS" in *-ffile-prefix-map=/tmp/soc/=*) ;; *) exit 1 ;; esac' \
    'modules_install:' "${tab}"'@mkdir -p "$$INSTALL_MOD_PATH/lib/modules/7.1.2-test/kernel" && echo in-tree > "$$INSTALL_MOD_PATH/lib/modules/7.1.2-test/kernel/base.ko"' \
    > src/upstream/Makefile
printf 'upstream' > src/upstream/arch/arm64/boot/dts/vendor/console.dts
printf 'base\n' > src/upstream/version
ln -s /tmp src/upstream/outside
tar -cf source.tar -C src upstream
for step in first:base:intermediate second:intermediate:final; do
    IFS=: read -r name before after <<< "$step"
    printf -- '--- a/version\n+++ b/version\n@@ -1 +1 @@\n-%s\n+%s\n' "$before" "$after" > "$name"
done
printf 'CONFIG_TEST=y\n' > config
printf 'CONFIG_TEST=y\nCONFIG_DROPPED=y\n' > dropped
printf 'consumer board' > consumer.dts
printf 'int x;\n' > driver.c
base=("archive|source.tar" "patch|first" "patch|second" "patch_fuzz|0" "build_user|builder" "build_host|builder")

params kernel.params "${base[@]}" "config|config" "dts|consumer.dts|vendor/console.dts" \
    "dtb_target|vendor/console.dtb" "builtin|driver.c|drivers/x.c" "output|$root/out/Image" "output|$root/out/console.dtb"
sh "$runner" Kernel kernel.params
[[ $(cat out/Image) == $'final\nobj-y += x.o' ]] || fail "Image: $(cat out/Image)"
[[ $(cat out/console.dtb) == "consumer board" ]] || fail "dtb: $(cat out/console.dtb)"

printf 'initrd-payload\n' > initramfs.cpio
params initrd.params "${base[@]}" "config|config" "initramfs|initramfs.cpio" "dts|consumer.dts|vendor/console.dts" \
    "dtb_target|vendor/console.dtb" "builtin|driver.c|drivers/x.c" "output|$root/out/Image-initrd" "output|$root/out/console-initrd.dtb"
sh "$runner" Kernel initrd.params
[[ $(cat out/Image-initrd) == $'final\nobj-y += x.o\ninitrd-payload' ]] || fail "Image-initrd: $(cat out/Image-initrd)"

# Kernel with modules and an out-of-tree packager: fixed build root, exported
# KCPPFLAGS prefix map, and byte-identical outputs across repeated runs.
printf 'mod-src\n' > fake_mod.txt
tar -cf fake_mod.tar fake_mod.txt
cat > fake_packager.sh <<'SH'
#!/bin/sh
set -eu
archive=$1 root=$2 release=$3 jobs=$4
[ "$PWD" = /tmp/soc ] || { echo "unexpected kernel PWD: $PWD" >&2; exit 1; }
case "${KCPPFLAGS:-}" in
    *-ffile-prefix-map=/tmp/soc/=*) ;;
    *) echo "missing KCPPFLAGS prefix map: ${KCPPFLAGS:-}" >&2; exit 1 ;;
esac
mkdir -p "$root/usr/lib/modules/$release/extra"
printf '%s\n%s\n' "$PWD" "$KCPPFLAGS" > "$root/usr/lib/modules/$release/extra/fake.ko"
SH
params mod_a.params "${base[@]}" "config|config" "dts|consumer.dts|vendor/console.dts" \
    "dtb_target|vendor/console.dtb" "builtin|driver.c|drivers/x.c" \
    "build_modules|1" "extra_module|fake_packager.sh|fake_mod.tar" \
    "output|$root/out/Image-a" "output|$root/out/console-a.dtb" "output|$root/out/modules-a.tar"
sh "$runner" Kernel mod_a.params
params mod_b.params "${base[@]}" "config|config" "dts|consumer.dts|vendor/console.dts" \
    "dtb_target|vendor/console.dtb" "builtin|driver.c|drivers/x.c" \
    "build_modules|1" "extra_module|fake_packager.sh|fake_mod.tar" \
    "output|$root/out/Image-b" "output|$root/out/console-b.dtb" "output|$root/out/modules-b.tar"
sh "$runner" Kernel mod_b.params
cmp -s out/Image-a out/Image-b || fail "Kernel Image is not deterministic"
cmp -s out/modules-a.tar out/modules-b.tar || fail "Kernel modules.tar is not deterministic"

params dropped.params "${base[@]}" "config|dropped" "dtb_target|vendor/console.dtb" "output|$root/out/a" "output|$root/out/b"
expect_failure "Unresolved Kconfig settings: CONFIG_DROPPED=y" Kernel dropped.params

params escape.params "${base[@]}" "config|config" "builtin|driver.c|outside/payload.c" "dtb_target|vendor/console.dtb" \
    "output|$root/out/a" "output|$root/out/b"
expect_failure "escapes staging tree" Kernel escape.params

params header.params "${base[@]}" "config|config" "builtin|driver.c|drivers/x.txt" "dtb_target|vendor/console.dtb" \
    "output|$root/out/a" "output|$root/out/b"
expect_failure "Built-in source must be" Kernel header.params

# Card inputs: refused before genimage runs.
printf 'payload' > payload
for invalid in "" "/bin/app" "usr/../bin/app" "usr//app" "./app"; do
    params invalid.params "layout|layout.cfg" "layout_image|card.img" "input|payload|$invalid" "output|$root/out/card.img"
    expect_failure "Invalid relative path" SDImage invalid.params
done
params duplicate.params "layout|layout.cfg" "layout_image|card.img" "input|payload|app" "input|payload|app" "output|$root/out/card.img"
expect_failure "Duplicate or existing destination: app" SDImage duplicate.params
[[ $(cat payload) == payload ]] || fail "the input changed"

# ATF stage validation and build with fake TF-A tree.
mkdir -p tfa_src/upstream
printf '%s\n' \
    'bl31:' "${tab}@mkdir -p build/\$(PLAT)/release && printf 'bl31-%s' '\$(PLAT)' > build/\$(PLAT)/release/bl31.bin" \
    > tfa_src/upstream/Makefile
tar -cf tfa.tar -C tfa_src upstream
params atf.params "archive|tfa.tar" "patch_fuzz|0" "build_user|builder" "build_host|builder" \
    "plat|sun50i_h616" "output|$root/out/bl31.bin"
sh "$runner" ATF atf.params
[[ $(cat out/bl31.bin) == "bl31-sun50i_h616" ]] || fail "ATF output: $(cat out/bl31.bin)"

params bad_plat.params "archive|tfa.tar" "patch_fuzz|0" "build_user|builder" "build_host|builder" \
    "plat|../evil" "output|$root/out/bl31.bin"
expect_failure "Invalid TF-A platform" ATF bad_plat.params

# SunxiUBoot stage validation and build with fake U-Boot tree.
mkdir -p uboot_src/upstream/configs uboot_src/upstream/tools
printf '%s\n' \
    'fake_sunxi_defconfig:' "${tab}@cp configs/fake_sunxi_defconfig .config" \
    'all:' "${tab}@cat .config \$(BL31) > u-boot-sunxi-with-spl.bin" \
    > uboot_src/upstream/Makefile
cat > uboot_src/upstream/tools/mkimage <<'SH'
#!/bin/sh
prev=
for arg in "$@"; do
    if [ "$prev" = -d ]; then src=$arg; fi
    prev=$arg
    last=$arg
done
cp "$src" "$last"
SH
chmod +x uboot_src/upstream/tools/mkimage
tar -cf uboot.tar -C uboot_src upstream
printf 'CONFIG_SUNXI=y\n' > fake_sunxi_defconfig
printf 'booti\n' > boot.cmd
params sunxi.params "archive|uboot.tar" "patch_fuzz|0" "build_user|builder" "build_host|builder" \
    "defconfig|fake_sunxi_defconfig" "bl31|out/bl31.bin" "boot_command|boot.cmd" \
    "script_name|Gizlet H700" "output|$root/out/u-boot-sunxi-with-spl.bin" "output|$root/out/boot.scr"
sh "$runner" SunxiUBoot sunxi.params
[[ $(cat out/u-boot-sunxi-with-spl.bin) == $'CONFIG_SUNXI=y\nbl31-sun50i_h616' ]] || fail "SunxiUBoot output"
[[ $(cat out/boot.scr) == "booti" ]] || fail "SunxiUBoot script"

# RockchipUBoot stage validation and build with fake U-Boot tree.
mkdir -p rk_uboot_src/upstream/configs rk_uboot_src/upstream/tools
printf '%s\n' \
    'fake_rk_defconfig:' "${tab}@cp configs/fake_rk_defconfig .config" \
    'all:' "${tab}@cat .config \$(ROCKCHIP_TPL) \$(BL31) > u-boot-rockchip.bin" \
    > rk_uboot_src/upstream/Makefile
cp uboot_src/upstream/tools/mkimage rk_uboot_src/upstream/tools/mkimage
tar -cf rk_uboot.tar -C rk_uboot_src upstream
printf 'CONFIG_RK3568=y\n' > fake_rk_defconfig
printf 'ddr-rk3566\n' > tpl.bin
params rk_uboot.params "archive|rk_uboot.tar" "patch_fuzz|0" "build_user|builder" "build_host|builder" \
    "defconfig|fake_rk_defconfig" "bl31|out/bl31.bin" "tpl|tpl.bin" "boot_command|boot.cmd" \
    "script_name|Gizlet RK3566" "output|$root/out/u-boot-rockchip.bin" "output|$root/out/rk-boot.scr"
sh "$runner" RockchipUBoot rk_uboot.params
[[ $(cat out/u-boot-rockchip.bin) == $'CONFIG_RK3568=y\nddr-rk3566\nbl31-sun50i_h616' ]] || fail "RockchipUBoot output"
[[ $(cat out/rk-boot.scr) == "booti" ]] || fail "RockchipUBoot script"

# PatchedArchive stage: preserves top-level directory, applies patches in order
# without leaving .orig backups, produces byte-identical .tar.gz across runs,
# and rejects mismatched patches or multi-root archives.
params patch1.params "archive|source.tar" "patch|first" "patch_fuzz|0" "output|$root/out/mid.tar.gz"
sh "$runner" PatchedArchive patch1.params
params patch2.params "archive|out/mid.tar.gz" "patch|second" "patch_fuzz|0" "output|$root/out/final-a.tar.gz"
sh "$runner" PatchedArchive patch2.params
params patch2b.params "archive|out/mid.tar.gz" "patch|second" "patch_fuzz|0" "output|$root/out/final-b.tar.gz"
sh "$runner" PatchedArchive patch2b.params
cmp -s out/final-a.tar.gz out/final-b.tar.gz || fail "PatchedArchive is not deterministic"
mkdir -p verify-archive
tar -xzf out/final-a.tar.gz -C verify-archive
[[ $(cat verify-archive/upstream/version) == "final" ]] || fail "PatchedArchive version: $(cat verify-archive/upstream/version)"
[[ -z $(find verify-archive -name '*.orig') ]] || fail "PatchedArchive left .orig backup files"

params bad_patch.params "archive|source.tar" "patch|second" "patch_fuzz|0" "output|$root/out/bad.tar.gz"
expect_failure "FAILED" PatchedArchive bad_patch.params

mkdir -p multi/a multi/b
tar -cf multi.tar -C multi a b
params multi_root.params "archive|multi.tar" "patch_fuzz|0" "output|$root/out/multi.tar.gz"
expect_failure "Archive must have one leading directory" PatchedArchive multi_root.params

echo "runner stages check their inputs"
