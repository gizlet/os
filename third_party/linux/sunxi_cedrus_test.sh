#!/bin/sh
set -eu

sram_patch=$1
iommu_patch=$2
cedrus_patch=$3
h700_patch=$4
h700_osd_patch=$5
h700_rot_patch=$6
a133_patch=$7

# 1. sunxi-sram: refcounted multi-claim + H616 VE SRAM compatible.
grep -q '^\+.*allwinner,sun50i-h616-ve-sram' "$sram_patch"
grep -q '^\+.*claim_cnt' "$sram_patch"
grep -q '^\+.*of_parse_phandle_with_fixed_args' "$sram_patch"

# 2. sun50i-iommu: A100 variant without reset, resume_noirq restore, RD/WR combined write.
grep -q '^\+.*allwinner,sun50i-a100-iommu' "$iommu_patch"
grep -q '^\+.*\.has_reset = false' "$iommu_patch"
grep -q '^\+.*\.has_reset = true' "$iommu_patch"
grep -q '^\+.*NOIRQ_SYSTEM_SLEEP_PM_OPS(NULL, sun50i_iommu_resume_noirq)' "$iommu_patch"
grep -q '^\+.*sun50i_iommu_setup(iommu)' "$iommu_patch"
if grep -q '^\+.*iommu_write(iommu, IOMMU_DM_AUT_CTRL_REG(SUN50I_IOMMU_ACI_WR)' "$iommu_patch"; then
    echo "FAIL: separate ACI_WR write would clobber ACI_RD write-protection in $iommu_patch" >&2
    exit 1
fi

# 3. sunxi-cedrus: H616 256-bit DDR mode, A100 without 10-bit HEVC, bounded skip_bits, codec-switch reset.
grep -q '^\+.*allwinner,sun50i-h616-video-engine' "$cedrus_patch"
grep -q '^\+.*VE_MODE_DDR_MODE_BW_256' "$cedrus_patch"
grep -q '^\+.*allwinner,sun50i-a100-video-engine' "$cedrus_patch"
grep -q '^\+.*cedrus_wait_for(dev, VE_H264_STATUS,' "$cedrus_patch"
grep -q '^\+.*dev->last_codec != ctx->current_codec' "$cedrus_patch"

# Ensure A100 variant strictly excludes CEDRUS_CAPABILITY_H265_10_DEC (8-bit Main only).
a100_10bit=$(awk '
/static const struct cedrus_variant sun50i_a100_cedrus_variant = \{/ { in_blk = 1 }
in_blk && /CEDRUS_CAPABILITY_H265_10_DEC/ { print "bad"; exit }
in_blk && /^\+\};/ { exit }
' "$cedrus_patch")
if [ "$a100_10bit" = "bad" ]; then
    echo "FAIL: sun50i_a100_cedrus_variant must not advertise CEDRUS_CAPABILITY_H265_10_DEC" >&2
    exit 1
fi

# 4. H700 DE33 shared IOMMU domain: planes@100000 master 0, DMA mask, deferred drm_dev_set_dma_dev,
#    and both /dev/gizlet-osd + RG28XX rotation allocating from planes_dev.
grep -q '^\+.*iommus = <&iommu 0>;' "$h700_patch"
grep -q '^\+.*iommus = <&iommu 3>, <&iommu 2>;' "$h700_patch"
grep -q '^\+.*dma_set_mask_and_coherent(dev, DMA_BIT_MASK(32))' "$h700_patch"
grep -q '^\+.*drm_dev_set_dma_dev(drm, dma_dev);' "$h700_patch"
grep -q '^\+.*osd->dma_dev = get_device(mixer->planes_dev ? mixer->planes_dev : mixer->dev);' "$h700_osd_patch"
grep -q '^\+.*struct device \*dma_dev = mixer->planes_dev ? mixer->planes_dev : mixer->dev;' "$h700_rot_patch"
if grep -q '^\+.*dma_alloc_wc(mixer->dev,' "$h700_rot_patch"; then
    echo "FAIL: h700-sun4i-panel-rotation must allocate via planes_dev, not mixer->dev" >&2
    exit 1
fi

# 5. A133 DTSI: IOMMU (IRQ 66, no resets) + Cedrus VE (IRQ 94, master 2) + ve_sram + de2_sram.
grep -q '^\+.*compatible = "allwinner,sun50i-a100-iommu";' "$a133_patch"
grep -q '^\+.*interrupts = <GIC_SPI 66 IRQ_TYPE_LEVEL_HIGH>;' "$a133_patch"
grep -q '^\+.*compatible = "allwinner,sun50i-a100-video-engine";' "$a133_patch"
grep -q '^\+.*interrupts = <GIC_SPI 94 IRQ_TYPE_LEVEL_HIGH>;' "$a133_patch"
grep -q '^\+.*iommus = <&iommu 2>;' "$a133_patch"
grep -q '^\+.*compatible = "allwinner,sun50i-a100-ve-sram",' "$a133_patch"

echo "sunxi_cedrus_test: all cases passed"
