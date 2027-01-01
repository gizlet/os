#!/bin/sh
set -eu

patch=$1
FIXTURE=$(mktemp -d "${TMPDIR:-/tmp}/drm-gizlet-rot-test.XXXXXX")
trap 'rm -rf "$FIXTURE"' EXIT

# Extract the verbatim pure rotation core from drm-gizlet-rotation.patch so
# this host test executes the exact C math and tiled software rotator compiled
# into the RK3326 and H700 kernels.
awk '
/^\+\/\* GIZLET_ROT_PURE_BEGIN \*\/$/ { inside = 1; next }
inside && /^\+\/\* GIZLET_ROT_PURE_END \*\/$/ { inside = 0; found = 1; exit }
inside && /^\+/ { print substr($0, 2) }
END { if (!found) exit 1 }
' "$patch" > "$FIXTURE/rot_pure.inc.c"

if [ ! -s "$FIXTURE/rot_pure.inc.c" ]; then
    echo "FAIL: extracted drm_gizlet_rot pure snippet is empty" >&2
    exit 1
fi

cat > "$FIXTURE/test.c" <<'EOF'
#include <errno.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef uint8_t u8;
typedef uint16_t u16;
typedef uint32_t u32;
typedef uint64_t u64;
typedef int32_t s32;
typedef uint64_t phys_addr_t;

enum drm_panel_orientation {
	DRM_MODE_PANEL_ORIENTATION_UNKNOWN = -1,
	DRM_MODE_PANEL_ORIENTATION_NORMAL = 0,
	DRM_MODE_PANEL_ORIENTATION_BOTTOM_UP,
	DRM_MODE_PANEL_ORIENTATION_LEFT_UP,
	DRM_MODE_PANEL_ORIENTATION_RIGHT_UP,
};

struct sg_table;

struct drm_gizlet_rot_rect {
	s32 x;
	s32 y;
	u32 w;
	u32 h;
};

struct drm_gizlet_rot_job {
	u16 angle;
	u8 cpp;
	u32 fourcc;
	u32 src_w;
	u32 src_h;
	u32 src_x;
	u32 src_y;
	u32 src_stride;
	u32 dst_stride;
	u32 src_offset;
	u32 dst_offset;
	size_t src_size;
	size_t dst_size;
	struct sg_table *src_sgt;
	struct sg_table *dst_sgt;
	phys_addr_t src_phys;
	phys_addr_t dst_phys;
	const void *src_vaddr;
	void *dst_vaddr;
};

typedef int (*drm_gizlet_hw_rotate_fn)(const struct drm_gizlet_rot_job *job);

#include "rot_pure.inc.c"

static void fail(const char *msg)
{
	fprintf(stderr, "FAIL: %s\n", msg);
	exit(1);
}

static u32 pixel32(u32 x, u32 y)
{
	return 0xA0000000U | ((y & 0xFFFU) << 12) | (x & 0xFFFU);
}

static u16 pixel16(u32 x, u32 y)
{
	return (u16)(((y * 37U + x * 13U + 7U) ^ (x << 5)) & 0xFFFFU);
}

static void check_blit32(const char *name, u32 full_w, u32 full_h,
			 u32 sx, u32 sy, u32 sw, u32 sh, u16 angle)
{
	u32 src_stride = (full_w * 4U + 63U) & ~63U;
	u32 dst_w = (angle == 90 || angle == 270) ? sh : sw;
	u32 dst_h = (angle == 90 || angle == 270) ? sw : sh;
	u32 dst_stride = (dst_w * 4U + 63U) & ~63U;
	u8 *src = calloc(full_h, src_stride);
	u8 *dst = malloc((size_t)dst_h * dst_stride);
	u32 x, y;

	if (!src || !dst)
		fail("oom32");
	memset(dst, 0xCC, (size_t)dst_h * dst_stride);

	for (y = 0; y < full_h; y++) {
		u32 *row = (u32 *)(src + (size_t)y * src_stride);
		for (x = 0; x < full_w; x++)
			row[x] = pixel32(x, y);
	}

	drm_gizlet_rot_sw_blit_pure(src, src_stride, dst, dst_stride,
				    sx, sy, sw, sh, 4, angle);

	for (y = 0; y < sh; y++) {
		for (x = 0; x < sw; x++) {
			u32 px, py, got, want;

			if (angle == 270) {
				px = y;
				py = sw - 1U - x;
			} else if (angle == 90) {
				px = sh - 1U - y;
				py = x;
			} else {
				px = sw - 1U - x;
				py = sh - 1U - y;
			}
			got = ((const u32 *)(dst + (size_t)py * dst_stride))[px];
			want = pixel32(sx + x, sy + y);
			if (got != want) {
				fprintf(stderr,
					"FAIL %s (angle=%u): (%u,%u)->(%u,%u) got=0x%08x want=0x%08x\n",
					name, angle, x, y, px, py, got, want);
				exit(1);
			}
		}
	}

	free(src);
	free(dst);
}

static void check_blit16(const char *name, u32 sw, u32 sh, u16 angle)
{
	u32 src_stride = (sw * 2U + 63U) & ~63U;
	u32 dst_w = (angle == 90 || angle == 270) ? sh : sw;
	u32 dst_h = (angle == 90 || angle == 270) ? sw : sh;
	u32 dst_stride = (dst_w * 2U + 63U) & ~63U;
	u8 *src = calloc(sh, src_stride);
	u8 *dst = calloc(dst_h, dst_stride);
	u32 x, y;

	if (!src || !dst)
		fail("oom16");

	for (y = 0; y < sh; y++) {
		u16 *row = (u16 *)(src + (size_t)y * src_stride);
		for (x = 0; x < sw; x++)
			row[x] = pixel16(x, y);
	}

	drm_gizlet_rot_sw_blit_pure(src, src_stride, dst, dst_stride,
				    0, 0, sw, sh, 2, angle);

	for (y = 0; y < sh; y++) {
		for (x = 0; x < sw; x++) {
			u32 px, py;
			u16 got, want;

			if (angle == 270) {
				px = y;
				py = sw - 1U - x;
			} else if (angle == 90) {
				px = sh - 1U - y;
				py = x;
			} else {
				px = sw - 1U - x;
				py = sh - 1U - y;
			}
			got = ((const u16 *)(dst + (size_t)py * dst_stride))[px];
			want = pixel16(x, y);
			if (got != want) {
				fprintf(stderr,
					"FAIL %s (angle=%u): (%u,%u)->(%u,%u) got=0x%04x want=0x%04x\n",
					name, angle, x, y, px, py, got, want);
				exit(1);
			}
		}
	}

	free(src);
	free(dst);
}

static int mock_hw_calls;

static int mock_hw_ok(const struct drm_gizlet_rot_job *job)
{
	mock_hw_calls++;
	/* Mark first destination word to prove hardware hook ran without SW overwrite. */
	if (job->dst_vaddr)
		*(u32 *)((u8 *)job->dst_vaddr + job->dst_offset) = 0xDEADBEEFU;
	return 0;
}

static int mock_hw_fail(const struct drm_gizlet_rot_job *job)
{
	(void)job;
	mock_hw_calls++;
	return -EOPNOTSUPP;
}

int main(void)
{
	const u16 angles[3] = { 90, 180, 270 };
	size_t i;

	/* Orientation mapping */
	if (drm_gizlet_rot_angle_from_ori(DRM_MODE_PANEL_ORIENTATION_UNKNOWN) != 0 ||
	    drm_gizlet_rot_angle_from_ori(DRM_MODE_PANEL_ORIENTATION_NORMAL) != 0 ||
	    drm_gizlet_rot_angle_from_ori(DRM_MODE_PANEL_ORIENTATION_RIGHT_UP) != 90 ||
	    drm_gizlet_rot_angle_from_ori(DRM_MODE_PANEL_ORIENTATION_BOTTOM_UP) != 180 ||
	    drm_gizlet_rot_angle_from_ori(DRM_MODE_PANEL_ORIENTATION_LEFT_UP) != 270)
		fail("orientation mapping");

	if (drm_gizlet_rot_swaps_axes_pure(0) ||
	    drm_gizlet_rot_swaps_axes_pure(180) ||
	    !drm_gizlet_rot_swaps_axes_pure(90) ||
	    !drm_gizlet_rot_swaps_axes_pure(270))
		fail("swaps_axes");

	/* Probe maxX/maxY adjustment for fbdev hotplug reprobe on rotated portrait panels */
	{
		u32 mx, my;

		/* RGB10Max2 / RGB10 Max 1: logical 854x480 fbdev bounds vs physical 480x854 mode */
		mx = 854; my = 480;
		drm_gizlet_rot_adjust_max_size_pure(270, &mx, &my);
		if (mx != 480 || my != 854)
			fail("adjust_max_size 270 rgb10max2");

		/* RG28XX: logical 640x480 fbdev bounds vs physical 480x640 mode */
		mx = 640; my = 480;
		drm_gizlet_rot_adjust_max_size_pure(270, &mx, &my);
		if (mx != 480 || my != 640)
			fail("adjust_max_size 270 rg28xx");

		/* 90 deg also swaps axes */
		mx = 854; my = 480;
		drm_gizlet_rot_adjust_max_size_pure(90, &mx, &my);
		if (mx != 480 || my != 854)
			fail("adjust_max_size 90");

		/* 0 and 180 deg keep bounds unchanged */
		mx = 854; my = 480;
		drm_gizlet_rot_adjust_max_size_pure(0, &mx, &my);
		if (mx != 854 || my != 480)
			fail("adjust_max_size 0");
		drm_gizlet_rot_adjust_max_size_pure(180, &mx, &my);
		if (mx != 854 || my != 480)
			fail("adjust_max_size 180");

		/* Single-axis 0 (unbounded) swaps onto the corresponding physical axis */
		mx = 854; my = 0;
		drm_gizlet_rot_adjust_max_size_pure(270, &mx, &my);
		if (mx != 0 || my != 854)
			fail("adjust_max_size 270 single-axis x");
		mx = 0; my = 480;
		drm_gizlet_rot_adjust_max_size_pure(90, &mx, &my);
		if (mx != 480 || my != 0)
			fail("adjust_max_size 90 single-axis y");
		mx = 0; my = 0;
		drm_gizlet_rot_adjust_max_size_pure(270, &mx, &my);
		if (mx != 0 || my != 0)
			fail("adjust_max_size 270 zero");
	}

	/* Mode timing swap + exact round-trip + refresh rate preservation (RGB10Max2 480x854) */
	{
		struct drm_gizlet_rot_timings orig = {
			.hdisplay = 480, .hsync_start = 482, .hsync_end = 492, .htotal = 494,
			.vdisplay = 854, .vsync_start = 866, .vsync_end = 868, .vtotal = 928,
		};
		struct drm_gizlet_rot_timings t = orig;
		u32 orig_pixels = (u32)orig.htotal * orig.vtotal;

		drm_gizlet_rot_swap_timings(&t);
		if (t.hdisplay != 854 || t.vdisplay != 480 ||
		    t.hsync_start != 866 || t.hsync_end != 868 || t.htotal != 928 ||
		    t.vsync_start != 482 || t.vsync_end != 492 || t.vtotal != 494 ||
		    (u32)t.htotal * t.vtotal != orig_pixels)
			fail("mode swap 480x854 -> 854x480");

		drm_gizlet_rot_swap_timings(&t);
		if (memcmp(&t, &orig, sizeof(orig)) != 0)
			fail("mode swap round-trip");
	}

	/* Sub-rectangle mapping for volume capsule (300,18,256,64) on 854x480 */
	{
		struct drm_gizlet_rot_rect cap = { .x = 300, .y = 18, .w = 256, .h = 64 };
		struct drm_gizlet_rot_rect out;

		drm_gizlet_rot_rect_to_phys_pure(270, 854, 480, &cap, &out);
		if (out.x != 18 || out.y != 298 || out.w != 64 || out.h != 256)
			fail("rect_to_phys 270");

		drm_gizlet_rot_rect_to_phys_pure(90, 854, 480, &cap, &out);
		if (out.x != 398 || out.y != 300 || out.w != 64 || out.h != 256)
			fail("rect_to_phys 90");

		drm_gizlet_rot_rect_to_phys_pure(180, 854, 480, &cap, &out);
		if (out.x != 298 || out.y != 398 || out.w != 256 || out.h != 64)
			fail("rect_to_phys 180");

		drm_gizlet_rot_rect_to_phys_pure(0, 854, 480, &cap, &out);
		if (out.x != 300 || out.y != 18 || out.w != 256 || out.h != 64)
			fail("rect_to_phys 0");
	}

	/* Full panels (RGB10 Max 854x480, RG28XX 640x480), sub-rect crop, and odd non-tile-multiple sizes */
	for (i = 0; i < 3; i++) {
		u16 a = angles[i];
		check_blit32("rgb10max-854x480", 854, 480, 0, 0, 854, 480, a);
		check_blit32("rg28xx-640x480", 640, 480, 0, 0, 640, 480, a);
		check_blit32("osd-subrect", 856, 480, 17, 13, 256, 64, a);
		check_blit32("odd-17x23", 31, 37, 5, 7, 17, 23, a);
		check_blit32("tiny-1x1", 8, 8, 3, 2, 1, 1, a);
		check_blit16("rgb565-854x480", 854, 480, a);
		check_blit16("rgb565-odd-19x33", 19, 33, a);
	}

	/* Dispatch hook: (1) HW hook wins when returning 0, (2) NULL or error falls back to SW */
	{
		u32 src_buf[4 * 2] = { 1, 2, 3, 4, 5, 6, 7, 8 };
		u32 dst_buf[4 * 2] = { 0 };
		struct drm_gizlet_rot_job job = {
			.angle = 270,
			.cpp = 4,
			.src_w = 4,
			.src_h = 2,
			.src_stride = 16,
			.dst_stride = 8,
			.src_vaddr = src_buf,
			.dst_vaddr = dst_buf,
		};

		mock_hw_calls = 0;
		if (drm_gizlet_rot_dispatch_pure(mock_hw_ok, &job) != 0 ||
		    mock_hw_calls != 1 || dst_buf[0] != 0xDEADBEEFU)
			fail("dispatch hw_ok");

		memset(dst_buf, 0, sizeof(dst_buf));
		if (drm_gizlet_rot_dispatch_pure(mock_hw_fail, &job) != 0 ||
		    mock_hw_calls != 2)
			fail("dispatch hw_fail fallback");
		/* Under 270 deg, src(3,0)=4 maps to dst(0,0); src(0,0)=1 maps to dst(0,3). */
		if (dst_buf[0] != 4 || dst_buf[1] != 8 || dst_buf[6] != 1 || dst_buf[7] != 5)
			fail("dispatch hw_fail pixel verify");

		memset(dst_buf, 0, sizeof(dst_buf));
		if (drm_gizlet_rot_dispatch_pure(NULL, &job) != 0 ||
		    dst_buf[0] != 4 || dst_buf[7] != 5)
			fail("dispatch NULL hook SW fallback");
	}

	/* Plane capability filtering for rotated CRTCs (strip AFBC / YUV / multi-plane) */
	{
		const u64 mod_linear = 0ULL;
		const u64 mod_afbc_1 = 0x0800000000000011ULL;
		const u64 mod_afbc_2 = 0x0800000000000051ULL;
		u64 mods_mixed[3] = { mod_afbc_1, mod_linear, mod_afbc_2 };
		u64 mods_afbc_only[2] = { mod_afbc_1, mod_afbc_2 };

		if (drm_gizlet_rot_filter_mods_pure(mods_mixed, 3, mod_linear) != 1 ||
		    mods_mixed[0] != mod_linear)
			fail("filter_mods mixed -> linear only");
		if (drm_gizlet_rot_filter_mods_pure(mods_afbc_only, 2, mod_linear) != 0)
			fail("filter_mods afbc only -> 0");

		if (!drm_gizlet_rot_can_rotate_fmt_pure(false, 1, 2) ||
		    !drm_gizlet_rot_can_rotate_fmt_pure(false, 1, 4) ||
		    drm_gizlet_rot_can_rotate_fmt_pure(true, 1, 2) ||
		    drm_gizlet_rot_can_rotate_fmt_pure(false, 2, 4) ||
		    drm_gizlet_rot_can_rotate_fmt_pure(false, 1, 3) ||
		    drm_gizlet_rot_can_rotate_fmt_pure(false, 1, 1))
			fail("can_rotate_fmt");
	}

	printf("drm_gizlet_rot_test: all cases passed\n");
	return 0;
}
EOF

cc -std=c99 -Wall -Wextra -Werror -O2 -I "$FIXTURE" "$FIXTURE/test.c" -o "$FIXTURE/test"
"$FIXTURE/test"
