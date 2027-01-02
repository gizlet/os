#!/bin/sh
set -eu

osd_patch=$1
FIXTURE=$(mktemp -d "${TMPDIR:-/tmp}/rockchip-vop2-osd-test.XXXXXX")
trap 'rm -rf "$FIXTURE"' EXIT

# Extract the verbatim pure C helpers from the RK3566 VOP2 OSD patch so this
# test compiles and executes the exact geometry, borrow-window, layer/port
# mux, alpha, and LAYERSEL_REGDONE_SEL logic built into the RK3566 kernel.
awk '
/^\+\/\* GIZLET_VOP2_OSD_HELPERS_BEGIN \*\/$/ { inside = 1; next }
inside && /^\+\/\* GIZLET_VOP2_OSD_HELPERS_END \*\/$/ { inside = 0; found = 1; exit }
inside && /^\+/ { print substr($0, 2) }
END { if (!found) exit 1 }
' "$osd_patch" > "$FIXTURE/helpers.inc.c"

if [ ! -s "$FIXTURE/helpers.inc.c" ]; then
    echo "FAIL: extracted RK3566 VOP2 OSD helper snippet is empty" >&2
    exit 1
fi

cat > "$FIXTURE/test.c" <<'EOF'
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>

typedef uint8_t u8;
typedef uint16_t u16;
typedef uint32_t u32;
typedef uint64_t u64;
typedef int32_t s32;
typedef uint8_t __u8;
typedef uint16_t __u16;
typedef uint32_t __u32;
typedef int32_t __s32;

enum vop2_layer_phy_id {
	ROCKCHIP_VOP2_CLUSTER0 = 0,
	ROCKCHIP_VOP2_CLUSTER1,
	ROCKCHIP_VOP2_ESMART0,
	ROCKCHIP_VOP2_ESMART1,
	ROCKCHIP_VOP2_SMART0,
	ROCKCHIP_VOP2_SMART1,
	ROCKCHIP_VOP2_CLUSTER2,
	ROCKCHIP_VOP2_CLUSTER3,
	ROCKCHIP_VOP2_ESMART2,
	ROCKCHIP_VOP2_ESMART3,
	ROCKCHIP_VOP2_PHY_ID_INVALID = -1,
};

#include "helpers.inc.c"

static void expect_u32(const char *name, u32 got, u32 want)
{
	if (got != want) {
		fprintf(stderr, "FAIL %s: got=0x%x (%u) want=0x%x (%u)\n",
			name, got, got, want, want);
		exit(1);
	}
}

static void expect_int(const char *name, int got, int want)
{
	if (got != want) {
		fprintf(stderr, "FAIL %s: got=%d want=%d\n", name, got, want);
		exit(1);
	}
}

static void expect_bool(const char *name, bool got, bool want)
{
	if (got != want) {
		fprintf(stderr, "FAIL %s: got=%d want=%d\n",
			name, got ? 1 : 0, want ? 1 : 0);
		exit(1);
	}
}

static unsigned int count_layer_sel_occurrences(u32 layer_sel, u8 sel_id)
{
	unsigned int slot, count = 0;

	for (slot = 0; slot < 8U; slot++) {
		if (((layer_sel >> (slot * 4U)) & 0xfU) == (sel_id & 0xfU))
			count++;
	}
	return count;
}

static u8 get_layer_slot(u32 layer_sel, unsigned int slot)
{
	return (u8)((layer_sel >> (slot * 4U)) & 0xfU);
}

int main(void)
{
	/* 1. ABI contract matching RK3326 / H700 / launcher osd.rs. */
	expect_u32("abi-info-size", (u32)sizeof(struct gizlet_osd_info), 32U);
	expect_u32("abi-commit-size", (u32)sizeof(struct gizlet_osd_commit), 24U);
	expect_u32("abi-magic", (u32)GIZLET_OSD_MAGIC, (u32)'G');
	expect_u32("abi-buf-count", GIZLET_OSD_BUF_COUNT, 2U);
	expect_u32("abi-max-w", GIZLET_OSD_MAX_W, 1280U);
	expect_u32("abi-max-h", GIZLET_OSD_MAX_H, 1024U);

	/* 2. Geometry validation: bounds, 2-px alignment, min 4x4, overflow. */
	expect_bool("rect-rg353-full",
		    vop2_osd_rect_valid(0, 0, 640, 480, 640, 480, 640, 480), true);
	expect_bool("rect-capsule",
		    vop2_osd_rect_valid(192, 12, 256, 68, 640, 480, 640, 480), true);
	expect_bool("rect-hdmi-720p",
		    vop2_osd_rect_valid(0, 0, 1280, 720, 1280, 1024, 1280, 720), true);
	expect_bool("rect-rgb30-720",
		    vop2_osd_rect_valid(0, 0, 720, 720, 720, 720, 720, 720), true);
	expect_bool("rect-2px-aligned",
		    vop2_osd_rect_valid(0, 0, 854, 480, 1280, 1024, 854, 480), true);
	expect_bool("rect-min-4x4",
		    vop2_osd_rect_valid(0, 0, 4, 4, 640, 480, 640, 480), true);
	expect_bool("rect-no-active-vp",
		    vop2_osd_rect_valid(0, 0, 640, 480, 640, 480, 0, 0), true);
	expect_bool("rect-too-small-w",
		    vop2_osd_rect_valid(0, 0, 2, 4, 640, 480, 640, 480), false);
	expect_bool("rect-too-small-h",
		    vop2_osd_rect_valid(0, 0, 4, 2, 640, 480, 640, 480), false);
	expect_bool("rect-odd-w",
		    vop2_osd_rect_valid(0, 0, 639, 480, 640, 480, 640, 480), false);
	expect_bool("rect-odd-h",
		    vop2_osd_rect_valid(0, 0, 640, 479, 640, 480, 640, 480), false);
	expect_bool("rect-neg-x",
		    vop2_osd_rect_valid(-4, 0, 64, 64, 640, 480, 640, 480), false);
	expect_bool("rect-neg-y",
		    vop2_osd_rect_valid(0, -4, 64, 64, 640, 480, 640, 480), false);
	expect_bool("rect-oob-crtc-x",
		    vop2_osd_rect_valid(600, 0, 64, 64, 640, 480, 640, 480), false);
	expect_bool("rect-oob-crtc-y",
		    vop2_osd_rect_valid(0, 440, 64, 64, 640, 480, 640, 480), false);
	expect_bool("rect-oob-max-w",
		    vop2_osd_rect_valid(0, 0, 644, 480, 640, 480, 1280, 720), false);
	expect_bool("rect-coord-too-large",
		    vop2_osd_rect_valid(4097, 0, 64, 64, 1280, 1024, 0, 0), false);

	/* 3. Borrow window selection matrix (DSI, HDMI, dual-VP, 0-VP, 1-VP). */
	expect_bool("dual-vp-none", vop2_osd_is_dual_vp(0U), false);
	expect_bool("dual-vp-single-vp0", vop2_osd_is_dual_vp(1U << 0), false);
	expect_bool("dual-vp-single-vp1", vop2_osd_is_dual_vp(1U << 1), false);
	expect_bool("dual-vp-both", vop2_osd_is_dual_vp((1U << 0) | (1U << 1)), true);
	expect_bool("dual-vp-three", vop2_osd_is_dual_vp(0x7U), true);
	expect_int("borrow-dsi-gets-smart0",
		   vop2_osd_borrow_phys_id(1U << 1, ROCKCHIP_VOP2_ESMART0,
					   1U << ROCKCHIP_VOP2_ESMART0, -1),
		   ROCKCHIP_VOP2_SMART0);
	expect_int("borrow-hdmi-gets-esmart0",
		   vop2_osd_borrow_phys_id(1U << 0, ROCKCHIP_VOP2_SMART0,
					   1U << ROCKCHIP_VOP2_SMART0, -1),
		   ROCKCHIP_VOP2_ESMART0);
	expect_int("borrow-none-when-0-vp",
		   vop2_osd_borrow_phys_id(0U, ROCKCHIP_VOP2_ESMART0,
					   1U << ROCKCHIP_VOP2_ESMART0, -1),
		   -1);
	expect_int("borrow-none-when-dual-vp",
		   vop2_osd_borrow_phys_id((1U << 0) | (1U << 1),
					   ROCKCHIP_VOP2_ESMART0,
					   1U << ROCKCHIP_VOP2_ESMART0, -1),
		   -1);
	expect_int("borrow-blocked-if-in-drm-mask",
		   vop2_osd_borrow_phys_id(1U << 1, ROCKCHIP_VOP2_ESMART0,
					   (1U << ROCKCHIP_VOP2_ESMART0) |
					   (1U << ROCKCHIP_VOP2_SMART0), -1),
		   -1);
	expect_int("borrow-1vp-static-reserve",
		   vop2_osd_borrow_phys_id(1U << 1, ROCKCHIP_VOP2_SMART0,
					   1U << ROCKCHIP_VOP2_SMART0,
					   ROCKCHIP_VOP2_ESMART0),
		   ROCKCHIP_VOP2_ESMART0);
	expect_int("borrow-unknown-primary",
		   vop2_osd_borrow_phys_id(1U << 1, ROCKCHIP_VOP2_CLUSTER0,
					   1U << ROCKCHIP_VOP2_CLUSTER0, -1),
		   -1);

	/* 4. Layer placement (including nplanes == 0 and unordered zpos). */
	{
		u8 zpos_out = 0xff, layer_out = 0xff;
		u8 z1[1] = { 0 };
		u8 z2[2] = { 1, 0 };
		u8 z3[3] = { 0, 1, 2 };

		expect_bool("layer-nplanes-0",
			    vop2_osd_choose_layer(3, 3, NULL, 0, &zpos_out, &layer_out),
			    true);
		expect_u32("layer-nplanes-0-zpos", zpos_out, 0);
		expect_u32("layer-nplanes-0-id", layer_out, 3);

		expect_bool("layer-nplanes-1",
			    vop2_osd_choose_layer(3, 3, z1, 1, &zpos_out, &layer_out),
			    true);
		expect_u32("layer-nplanes-1-zpos", zpos_out, 1);
		expect_u32("layer-nplanes-1-id", layer_out, 4);

		expect_bool("layer-nplanes-2-unordered",
			    vop2_osd_choose_layer(0, 3, z2, 2, &zpos_out, &layer_out),
			    true);
		expect_u32("layer-nplanes-2-zpos", zpos_out, 2);
		expect_u32("layer-nplanes-2-id", layer_out, 2);

		expect_bool("layer-slice-full",
			    vop2_osd_choose_layer(3, 3, z3, 3, &zpos_out, &layer_out),
			    false);
		expect_bool("layer-exceeds-8",
			    vop2_osd_choose_layer(6, 3, z2, 2, &zpos_out, &layer_out),
			    false);
	}

	/* 5. OVL_LAYER_SEL / OVL_PORT_SEL slice building, dedup, park & unbind. */
	{
		struct vop2_osd_slice_plane vp1_drm[1] = {
			{ .phys_id = ROCKCHIP_VOP2_ESMART0, .layer_sel_id = 2, .zpos = 0 },
		};
		/* Boot-reset value where Smart0 (3) still sits in VP0's slice L1. */
		u32 init_layer = 0x00765430U | (3U << 4);
		u32 init_port = 0x00000852U; /* Smart0->vp0, Esmart0->vp0 */
		u32 layer_sel = 0, port_sel = 0;

		/* 5a. Borrow Smart0 onto VP1 (L4) -> deduplicates stale L1=3 to 0xf. */
		vop2_osd_build_slice_regs(init_layer, init_port, 1, 3, 3, 6U,
					  vp1_drm, 1,
					  true, ROCKCHIP_VOP2_SMART0, 3, 4,
					  false, 0, 0,
					  &layer_sel, &port_sel);
		expect_u32("dsi-borrow-L3-esmart0", get_layer_slot(layer_sel, 3), 2);
		expect_u32("dsi-borrow-L4-smart0", get_layer_slot(layer_sel, 4), 3);
		expect_u32("dsi-borrow-L5-empty", get_layer_slot(layer_sel, 5), 0xf);
		expect_u32("dsi-borrow-L1-dedup", get_layer_slot(layer_sel, 1), 0xf);
		expect_u32("dsi-borrow-smart0-unique",
			   count_layer_sel_occurrences(layer_sel, 3), 1);
		expect_int("dsi-borrow-port-smart0",
			   vop2_osd_get_port_sel(port_sel, ROCKCHIP_VOP2_SMART0), 1);
		expect_int("dsi-borrow-port-esmart0",
			   vop2_osd_get_port_sel(port_sel, ROCKCHIP_VOP2_ESMART0), 1);

		/* 5b. Normal hide on VP1: remove L4, keep Smart0 parked on VP1. */
		u32 hide_layer = 0, hide_port = 0;
		vop2_osd_build_slice_regs(layer_sel, port_sel, 1, 3, 3, 6U,
					  vp1_drm, 1,
					  false, 0, 0xf, 0,
					  false, 0, 0,
					  &hide_layer, &hide_port);
		expect_u32("dsi-hide-L3-esmart0", get_layer_slot(hide_layer, 3), 2);
		expect_u32("dsi-hide-L4-empty", get_layer_slot(hide_layer, 4), 0xf);
		expect_u32("dsi-hide-port-unchanged", hide_port, port_sel);

		/* 5c. True unbind on dual-VP enable: preserve VP1 DRM, restore Smart0->VP0. */
		u32 unbind_layer = 0, unbind_port = 0;
		vop2_osd_build_slice_regs(layer_sel, port_sel, 1, 3, 3, 6U,
					  vp1_drm, 1,
					  false, 0, 0xf, 0,
					  true, ROCKCHIP_VOP2_SMART0, 0,
					  &unbind_layer, &unbind_port);
		expect_u32("dual-unbind-L3-esmart0", get_layer_slot(unbind_layer, 3), 2);
		expect_u32("dual-unbind-L4-empty", get_layer_slot(unbind_layer, 4), 0xf);
		expect_int("dual-unbind-port-smart0-vp0",
			   vop2_osd_get_port_sel(unbind_port, ROCKCHIP_VOP2_SMART0), 0);
		expect_int("dual-unbind-port-esmart0-vp1",
			   vop2_osd_get_port_sel(unbind_port, ROCKCHIP_VOP2_ESMART0), 1);

		/* 5d. Empty slice build with port restore (0 DRM planes + unbind). */
		u32 clr_layer = 0, clr_port = 0;
		vop2_osd_build_slice_regs(layer_sel, port_sel, 1, 3, 3, 6U,
					  NULL, 0,
					  false, 0, 0xf, 0,
					  true, ROCKCHIP_VOP2_SMART0, 0,
					  &clr_layer, &clr_port);
		expect_u32("disable-L3-empty", get_layer_slot(clr_layer, 3), 0xf);
		expect_u32("disable-L4-empty", get_layer_slot(clr_layer, 4), 0xf);
		expect_u32("disable-L5-empty", get_layer_slot(clr_layer, 5), 0xf);
		expect_int("disable-port-smart0-vp0",
			   vop2_osd_get_port_sel(clr_port, ROCKCHIP_VOP2_SMART0), 0);

		/* 5e. Zero DRM planes with OSD at L3 (app-launch transition). */
		u32 zero_layer = 0, zero_port = 0;
		vop2_osd_build_slice_regs(clr_layer, clr_port, 1, 3, 3, 6U,
					  NULL, 0,
					  true, ROCKCHIP_VOP2_SMART0, 3, 3,
					  false, 0, 0,
					  &zero_layer, &zero_port);
		expect_u32("zero-drm-L3-smart0", get_layer_slot(zero_layer, 3), 3);
		expect_u32("zero-drm-L4-empty", get_layer_slot(zero_layer, 4), 0xf);
		expect_int("zero-drm-port-smart0-vp1",
			   vop2_osd_get_port_sel(zero_port, ROCKCHIP_VOP2_SMART0), 1);

		/* 5f. Cluster0 (sel_id=0) dedup on 6-layer RK3566 preserves bits [31:24]. */
		{
			struct vop2_osd_slice_plane c0_drm[1] = {
				{ .phys_id = ROCKCHIP_VOP2_CLUSTER0, .layer_sel_id = 0, .zpos = 0 },
			};
			u32 c0_layer = 0, c0_port = 0;

			vop2_osd_build_slice_regs(0x00ff2f00U, init_port, 1, 3, 3, 6U,
						  c0_drm, 1,
						  false, 0, 0xf, 0,
						  false, 0, 0,
						  &c0_layer, &c0_port);
			expect_u32("rk3566-c0-L3", get_layer_slot(c0_layer, 3), 0);
			expect_u32("rk3566-c0-L0-dedup", get_layer_slot(c0_layer, 0), 0xf);
			expect_u32("rk3566-c0-L1-dedup", get_layer_slot(c0_layer, 1), 0xf);
			expect_u32("rk3566-c0-reserved-zero", c0_layer & 0xff000000U, 0U);

			/* On 8-layer RK3588, slots 6 and 7 are real and get deduplicated. */
			expect_u32("rk3588-c0-dedup-upper",
				   vop2_osd_clear_dup_layer_sel(0x00ff2f10U, 0, 8U),
				   0xffff2f1fU);
		}
	}

	/* 6. LAYERSEL_REGDONE_SEL preservation on no-op & cross-VP wait guard. */
	{
		/* VP1 pending selection (bits 31:30 = 1) must survive VP0 no-op commit. */
		u32 ctrl = (1U << 30) | (1U << 28);
		u32 noop_vp0 = vop2_osd_update_ovl_ctrl(ctrl, 0, false, false);
		expect_u32("ovl-ctrl-noop-preserves-sel", (noop_vp0 >> 30) & 3U, 1U);
		expect_u32("ovl-ctrl-clears-imd", (noop_vp0 >> 28) & 1U, 0U);
		expect_u32("ovl-ctrl-yuv0-clear", noop_vp0 & 1U, 0U);

		/* Real change on VP0 with YUV output switches sel to 0 and sets YUV_MODE(0). */
		u32 chg_vp0 = vop2_osd_update_ovl_ctrl(noop_vp0, 0, true, true);
		expect_u32("ovl-ctrl-chg-sets-sel0", (chg_vp0 >> 30) & 3U, 0U);
		expect_u32("ovl-ctrl-chg-sets-yuv0", chg_vp0 & 1U, 1U);

		/* Cross-VP wait condition: waits iff changed && atv!=old && other VP pending. */
		expect_bool("wait-other-vp-true",
			    vop2_osd_need_wait_other_vp(true, 0x1111U, 0x2222U,
							(1U << 0), 1, 3),
			    true);
		expect_bool("wait-only-self-pending-false",
			    vop2_osd_need_wait_other_vp(true, 0x1111U, 0x2222U,
							(1U << 1), 1, 3),
			    false);
		expect_bool("wait-noop-false",
			    vop2_osd_need_wait_other_vp(false, 0x1111U, 0x2222U,
							(1U << 0), 1, 3),
			    false);
		expect_bool("wait-already-latched-false",
			    vop2_osd_need_wait_other_vp(true, 0x2222U, 0x2222U,
							(1U << 0), 1, 3),
			    false);
	}

	/* 7. req.alpha -> 16-bit VOP2 global alpha conversion. */
	expect_u32("alpha-opaque", vop2_osd_glb_alpha(0xff), 0xffffU);
	expect_u32("alpha-half", vop2_osd_glb_alpha(0x80), 0x8080U);
	expect_u32("alpha-min", vop2_osd_glb_alpha(0x01), 0x0101U);
	expect_u32("alpha-zero", vop2_osd_glb_alpha(0x00), 0x0000U);

	/* 8. Mixer dirty detection against software cache + live hardware state. */
	{
		bool ld = false, pd = false;

		/* 8a. Steady state: cache and hardware both match -> no writes. */
		vop2_osd_eval_mixer_dirty(0x00ff2f10U, 0x00ff2f10U, 0x00ff2f10U,
					  0x01000852U, 0x01000852U, 0x01000852U,
					  0U, 1, 3, &ld, &pd);
		expect_bool("dirty-steady-layer", ld, false);
		expect_bool("dirty-steady-port", pd, false);

		/* 8b. Hardware active OVL_LAYER_SEL drifted (RG353V modeset black screen). */
		vop2_osd_eval_mixer_dirty(0x00ff2f10U, 0x00ff2f10U, 0x00ffff10U,
					  0x01000852U, 0x01000852U, 0x01000852U,
					  0U, 1, 3, &ld, &pd);
		expect_bool("dirty-hw-layer-drift", ld, true);
		expect_bool("dirty-hw-layer-drift-port", pd, false);

		/* 8c. Hardware active OVL_PORT_SEL drifted (power-domain reset). */
		vop2_osd_eval_mixer_dirty(0x00ff2f10U, 0x00ff2f10U, 0x00ff2f10U,
					  0x01000852U, 0x01000852U, 0x00000000U,
					  0U, 1, 3, &ld, &pd);
		expect_bool("dirty-hw-port-drift-layer", ld, false);
		expect_bool("dirty-hw-port-drift", pd, true);

		/* 8d. Another VP has pending REG_CFG_DONE or in-flight commit:
		 * preserve LAYERSEL_REGDONE_SEL on software no-op (T#110 guard). */
		vop2_osd_eval_mixer_dirty(0x00ff2f10U, 0x00ff2f10U, 0x00ffff10U,
					  0x01000852U, 0x01000852U, 0x00000852U,
					  1U << 0, 1, 3, &ld, &pd);
		expect_bool("dirty-other-vp-pending-layer", ld, false);
		expect_bool("dirty-other-vp-pending-port", pd, false);

		/* 8e. Only self VP pending: still heals active hardware mismatch. */
		vop2_osd_eval_mixer_dirty(0x00ff2f10U, 0x00ff2f10U, 0x00ffff10U,
					  0x01000852U, 0x01000852U, 0x01000852U,
					  1U << 1, 1, 3, &ld, &pd);
		expect_bool("dirty-self-vp-pending-layer", ld, true);
		expect_bool("dirty-self-vp-pending-port", pd, false);

		/* 8f. Real software change still marks dirty even when other VP pending. */
		vop2_osd_eval_mixer_dirty(0x00f32f10U, 0x00ff2f10U, 0x00ff2f10U,
					  0x11000852U, 0x01000852U, 0x01000852U,
					  1U << 0, 1, 3, &ld, &pd);
		expect_bool("dirty-sw-change-with-other-layer", ld, true);
		expect_bool("dirty-sw-change-with-other-port", pd, true);
	}

	printf("rockchip_vop2_osd_test: all cases passed\n");
	return 0;
}
EOF

cc -std=c11 -Wall -Wextra -Werror -O2 -I "$FIXTURE" "$FIXTURE/test.c" -o "$FIXTURE/test"
"$FIXTURE/test"

# Structural guards verifying critical ABI, locking, and concurrency invariants.
grep -q '^\+#define GIZLET_OSD_IOC_GET_INFO.*_IOR(GIZLET_OSD_MAGIC, 1, struct gizlet_osd_info)' "$osd_patch"
grep -q '^\+#define GIZLET_OSD_IOC_COMMIT.*_IOW(GIZLET_OSD_MAGIC, 2, struct gizlet_osd_commit)' "$osd_patch"
grep -q '^\+.*drm_gem_mmap_obj(&rk_obj->base, rk_obj->base.size, vma);' "$osd_patch"
grep -q '^\+.*WRITE_ONCE(vp->drm_commit_in_flight, true);' "$osd_patch"
grep -q '^\+.*WRITE_ONCE(vp->drm_commit_in_flight, false);' "$osd_patch"
grep -q '^\+.*vp->osd_armed_gen = gen;' "$osd_patch"
grep -q '^\+.*WRITE_ONCE(vp->osd_latched_gen,' "$osd_patch"
grep -q '^\+.*nvps == 1' "$osd_patch"
grep -q '^\+.*vop2_osd_glb_alpha(vop2->osd_alpha);' "$osd_patch"
grep -q '^\+.*if (vop2_osd_is_dual_vp(vop2->active_vp_mask))' "$osd_patch"
grep -q '^\+.*vop2_osd_eval_mixer_dirty(' "$osd_patch"
grep -q '^\+.*rk3568_vop2_wait_for_layer_cfg_done(vop2, layer_sel);' "$osd_patch"
awk '
/^@@ .* static void vop2_enable\(/ { in_enable = 1; next }
/^@@ / && in_enable { in_enable = 0 }
in_enable && /^\+.*mutex_lock\(&vop2->ovl_lock\);/ { locked = 1 }
in_enable && locked && /vop2->old_layer_sel = vop2_readl/ { saw_read = 1 }
in_enable && saw_read && /^\+.*mutex_unlock\(&vop2->ovl_lock\);/ { ok = 1 }
END { if (!ok) exit 1 }
' "$osd_patch"

# Guard against reintroducing unlatched OVL_LAYER_SEL clears across VP standby.
if grep -q '^\+.*clear_vp_slice' "$osd_patch"; then
    echo "FAIL: patch must not clear OVL_LAYER_SEL unlatched across VP standby" >&2
    exit 1
fi

# Guard against reintroducing synchronize_irq() frame-drop waits.
if grep -q '^\+.*synchronize_irq(' "$osd_patch"; then
    echo "FAIL: patch must use event_lock generation latch instead of synchronize_irq()" >&2
    exit 1
fi
