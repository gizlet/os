#!/bin/sh
set -eu

low_vol_patch=$1
reconcile_patch=$2
FIXTURE=$(mktemp -d "${TMPDIR:-/tmp}/rk817-soc-test.XXXXXX")
trap 'rm -rf "$FIXTURE"' EXIT

# Extract the verbatim pure C helpers from both shared Rockchip RK817 patches
# so this test compiles and executes the exact logic built into RK3326/RK3566.
awk '
/^\+\/\* GIZLET_RK817_LOW_VOL_STEP_BEGIN \*\/$/ { inside = 1; next }
inside && /^\+\/\* GIZLET_RK817_LOW_VOL_STEP_END \*\/$/ { inside = 0; found = 1; exit }
inside && /^\+/ { print substr($0, 2) }
END { if (!found) exit 1 }
' "$low_vol_patch" > "$FIXTURE/low_vol.inc.c"

awk '
/^\+\/\* GIZLET_RK817_SOC_RECONCILE_BEGIN \*\/$/ { inside = 1; next }
inside && /^\+\/\* GIZLET_RK817_SOC_RECONCILE_END \*\/$/ { inside = 0; found = 1; exit }
inside && /^\+/ { print substr($0, 2) }
END { if (!found) exit 1 }
' "$reconcile_patch" > "$FIXTURE/reconcile.inc.c"

if [ ! -s "$FIXTURE/low_vol.inc.c" ] || [ ! -s "$FIXTURE/reconcile.inc.c" ]; then
    echo "FAIL: extracted RK817 helper snippet is empty" >&2
    exit 1
fi

cat > "$FIXTURE/test.c" <<'EOF'
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>

static int rk_min(int a, int b)
{
	return a < b ? a : b;
}

static int rk_max(int a, int b)
{
	return a > b ? a : b;
}

#define min(a, b) rk_min((a), (b))
#define max(a, b) rk_max((a), (b))

#include "low_vol.inc.c"
#include "reconcile.inc.c"

struct ocv_point {
	int ocv_uv;
	int cap_pct;
};

/* soc/rockchip/rk3326/boards/common/r36-battery-common.dtsi */
static const struct ocv_point rk3326_ocv[] = {
	{ 4160000, 100 }, { 4100000, 95 }, { 4060000, 90 }, { 4015000, 85 },
	{ 3970000,  80 }, { 3930000, 75 }, { 3890000, 70 }, { 3855000, 65 },
	{ 3825000,  60 }, { 3800000, 55 }, { 3780000, 50 }, { 3760000, 45 },
	{ 3745000,  40 }, { 3730000, 35 }, { 3715000, 30 }, { 3700000, 25 },
	{ 3680000,  20 }, { 3650000, 15 }, { 3600000, 10 }, { 3530000,  5 },
	{ 3450000,   0 },
};

/* upstream rk3566-anbernic-rgxx3.dtsi */
static const struct ocv_point rk3566_ocv[] = {
	{ 4172000, 100 }, { 4054000, 95 }, { 3984000, 90 }, { 3926000, 85 },
	{ 3874000,  80 }, { 3826000, 75 }, { 3783000, 70 }, { 3746000, 65 },
	{ 3714000,  60 }, { 3683000, 55 }, { 3650000, 50 }, { 3628000, 45 },
	{ 3612000,  40 }, { 3600000, 35 }, { 3587000, 30 }, { 3571000, 25 },
	{ 3552000,  20 }, { 3525000, 15 }, { 3492000, 10 }, { 3446000,  5 },
	{ 3400000,   0 },
};

/* Matches Linux power_supply_ocv2cap_simple() linear interpolation. */
static int ocv2cap_pct(const struct ocv_point *tbl, size_t n, int uv)
{
	if (uv >= tbl[0].ocv_uv)
		return tbl[0].cap_pct;
	if (uv <= tbl[n - 1].ocv_uv)
		return tbl[n - 1].cap_pct;
	for (size_t i = 1; i < n; i++) {
		if (uv >= tbl[i].ocv_uv) {
			int num = (tbl[i - 1].cap_pct - tbl[i].cap_pct) *
				  (uv - tbl[i].ocv_uv);
			int den = tbl[i - 1].ocv_uv - tbl[i].ocv_uv;
			return num / den + tbl[i].cap_pct;
		}
	}
	return tbl[n - 1].cap_pct;
}

static int reconcile_with_table(const struct ocv_point *tbl, size_t n,
				int vmin_uv, int vmax_uv, int soc,
				int bat_uv, bool plugged_in)
{
	int floor_uv = max(vmin_uv, min(vmax_uv, bat_uv));
	int ceil_uv = max(vmin_uv, min(vmax_uv, bat_uv + RK817_BOOT_IR_CEIL_UV));
	int floor_soc = ocv2cap_pct(tbl, n, floor_uv) * 1000;
	int ceil_soc = ocv2cap_pct(tbl, n, ceil_uv) * 1000;

	return rk817_reconcile_voltage_soc(soc, floor_soc, ceil_soc, plugged_in);
}

static void expect_int(const char *name, int got, int want)
{
	if (got != want) {
		fprintf(stderr, "FAIL %s: got=%d want=%d\n", name, got, want);
		exit(1);
	}
}

static void verify_zero_false_positives(const char *label,
					const struct ocv_point *tbl, size_t n,
					int vmin_uv, int vmax_uv,
					int sag_uv)
{
	for (size_t i = 0; i < n; i++) {
		int true_soc = tbl[i].cap_pct * 1000;
		int bat_uv = tbl[i].ocv_uv - sag_uv;
		int got = reconcile_with_table(tbl, n, vmin_uv, vmax_uv,
					       true_soc, bat_uv, false);
		if (got != true_soc) {
			fprintf(stderr,
				"FAIL %s false positive at %d%% (vbat=%d uV, sag=%d uV): got=%d want=%d\n",
				label, tbl[i].cap_pct, bat_uv, sag_uv,
				got, true_soc);
			exit(1);
		}
	}
}

int main(void)
{
	const size_t n3326 = sizeof(rk3326_ocv) / sizeof(rk3326_ocv[0]);
	const size_t n3566 = sizeof(rk3566_ocv) / sizeof(rk3566_ocv[0]);
	int soc, ticks;

	/* Real field logs: unplugged cold-boot / wake stuck low after charging. */
	expect_int("field-4080mv-13.5pct",
		   reconcile_with_table(rk3326_ocv, n3326, 3450000, 4200000,
					13540, 4080250, false),
		   92000);
	expect_int("field-4100mv-38.3pct",
		   reconcile_with_table(rk3326_ocv, n3326, 3450000, 4200000,
					38300, 4100000, false),
		   95000);
	expect_int("field-3834mv-89pct-kept",
		   reconcile_with_table(rk3326_ocv, n3326, 3450000, 4200000,
					89000, 3834000, false),
		   89000);
	expect_int("rk3566-4060mv-25pct",
		   reconcile_with_table(rk3566_ocv, n3566, 3400000, 4172000,
					25000, 4060000, false),
		   95000);

	/* ROCKNIX 008 preservation: valid saved 94% kept near full voltage. */
	expect_int("rocknix-008-saved-94pct-4100mv",
		   reconcile_with_table(rk3326_ocv, n3326, 3450000, 4200000,
					94000, 4100000, false),
		   94000);
	expect_int("rocknix-008-saved-94pct-4200mv",
		   reconcile_with_table(rk3326_ocv, n3326, 3450000, 4200000,
					94000, 4200000, false),
		   94000);

	/* Warm-reboot 0% recovery vs genuine 0.5% low battery preservation. */
	expect_int("warmboot-0pct-recovers",
		   reconcile_with_table(rk3326_ocv, n3326, 3450000, 4200000,
					0, 3555000, false),
		   6000);
	expect_int("warmboot-0.5pct-preserved",
		   reconcile_with_table(rk3326_ocv, n3326, 3450000, 4200000,
					500, 3530000, false),
		   500);
	expect_int("warmboot-truly-dead-0pct",
		   reconcile_with_table(rk3326_ocv, n3326, 3450000, 4200000,
					0, 3450000, false),
		   0);

	/* Inflated SOC near UVLO clamped immediately to conservative ceiling. */
	expect_int("low-vol-3370mv-35pct",
		   reconcile_with_table(rk3326_ocv, n3326, 3450000, 4200000,
					35000, 3370000, false),
		   9000);
	expect_int("low-vol-3300mv-20pct",
		   reconcile_with_table(rk3326_ocv, n3326, 3450000, 4200000,
					20000, 3300000, false),
		   4000);
	expect_int("rk3566-low-vol-3300mv-35pct",
		   reconcile_with_table(rk3566_ocv, n3566, 3400000, 4172000,
					35000, 3300000, false),
		   14000);

	/* Zero false positives across 0%..100% on nominal (70 mV) & aged (225 mV) cells. */
	verify_zero_false_positives("rk3326-nominal-70mv", rk3326_ocv, n3326,
				    3450000, 4200000, 70000);
	verify_zero_false_positives("rk3326-aged-225mv", rk3326_ocv, n3326,
				    3450000, 4200000, 225000);
	verify_zero_false_positives("rk3566-nominal-70mv", rk3566_ocv, n3566,
				    3400000, 4172000, 70000);
	verify_zero_false_positives("rk3566-aged-225mv", rk3566_ocv, n3566,
				    3400000, 4172000, 225000);

	/* Plugged-in symmetry: never jump to 100% during CV, still clamp absurdly high SOC. */
	expect_int("plugged-cv-4200mv-20pct",
		   reconcile_with_table(rk3326_ocv, n3326, 3450000, 4200000,
					20000, 4200000, true),
		   20000);
	expect_int("plugged-dead-0pct-no-jump",
		   reconcile_with_table(rk3326_ocv, n3326, 3450000, 4200000,
					0, 3700000, true),
		   0);
	expect_int("plugged-inflated-3550mv-89pct",
		   reconcile_with_table(rk3326_ocv, n3326, 3450000, 4200000,
					89000, 3550000, true),
		   47000);

	/* Invalid lookup outputs (-1) never corrupt soc. */
	expect_int("invalid-bounds-ignored",
		   rk817_reconcile_voltage_soc(42000, -1, -1, false), 42000);

	/* Discharge current noise tolerance: allows 0 uA (rgb20s) and small noise, rejects charging. */
	expect_int("discharge-noise-threshold", RK817_DISCHARGE_CUR_NOISE_UA, 50000);

	/* Low-voltage step convergence: smooth above 3.30 V, proportional halving <= 3.30 V. */
	expect_int("low-step-already-at-target",
		   rk817_low_vol_next_soc(5000, 5000, 3250000), 5000);
	expect_int("low-step-normal-above-3300mv",
		   rk817_low_vol_next_soc(20000, 0, 3340000), 18500);
	expect_int("low-step-normal-clamps-target",
		   rk817_low_vol_next_soc(6000, 5000, 3340000), 5000);
	expect_int("low-step-fast-halves-gap",
		   rk817_low_vol_next_soc(35000, 0, 3300000), 17500);
	expect_int("low-step-fast-floor-4pct",
		   rk817_low_vol_next_soc(5000, 0, 3280000), 1000);

	/* From 35% at <= 3.30 V, must reach <= 1% within 4 ticks (32 s after debounce). */
	soc = 35000;
	for (ticks = 0; soc > 1000 && ticks < 20; ticks++) {
		int next = rk817_low_vol_next_soc(soc, 0, 3280000);
		if (next >= soc) {
			fprintf(stderr, "FAIL 35%% fast converge stalled at %d\n", soc);
			exit(1);
		}
		soc = next;
	}
	if (ticks > 4) {
		fprintf(stderr, "FAIL 35%% fast converge took %d ticks (want <= 4)\n", ticks);
		exit(1);
	}

	/* From 89% at <= 3.30 V, must reach <= 1% within 6 ticks (48 s) and then 0%. */
	soc = 89000;
	for (ticks = 0; soc > 1000 && ticks < 20; ticks++)
		soc = rk817_low_vol_next_soc(soc, 0, 3250000);
	if (ticks > 6) {
		fprintf(stderr, "FAIL 89%% fast converge took %d ticks (want <= 6)\n", ticks);
		exit(1);
	}
	expect_int("low-step-reaches-zero",
		   rk817_low_vol_next_soc(soc, 0, 3250000), 0);

	/* Synthetic full-charge ramp: monotonic and fast from low SOC to 100%. */
	expect_int("full-ramp-near-full", rk817_full_charge_next_soc(99500), 100000);
	expect_int("full-ramp-at-full", rk817_full_charge_next_soc(100000), 100000);
	expect_int("full-ramp-min-step", rk817_full_charge_next_soc(95000), 97000);
	soc = 13540;
	for (ticks = 0; soc < 100000 && ticks < 30; ticks++) {
		int next = rk817_full_charge_next_soc(soc);
		if (next <= soc || next > 100000) {
			fprintf(stderr, "FAIL full ramp invalid step %d -> %d\n", soc, next);
			exit(1);
		}
		soc = next;
	}
	if (soc != 100000 || ticks > 14) {
		fprintf(stderr, "FAIL full ramp from 13.5%% took %d ticks (soc=%d)\n",
			ticks, soc);
		exit(1);
	}

	printf("rk817_soc_test: all cases passed\n");
	return 0;
}
EOF

cc -std=c99 -Wall -Wextra -Werror -O2 -I "$FIXTURE" "$FIXTURE/test.c" -o "$FIXTURE/test"
"$FIXTURE/test"

# Verify shared wiring stays intact across both Rockchip patches.
grep -q '^\+static void rk817_bat_sync_soc(' "$low_vol_patch"
! grep -q '^\+static void rk817_bat_sync_soc(' "$reconcile_patch"
grep -q '^\+.*cur_avg_ua > RK817_DISCHARGE_CUR_NOISE_UA' "$low_vol_patch"
grep -q '^\+.*rk817_bat_reconcile_voltage(charger, bat_info, bat_uv,' "$reconcile_patch"
grep -q '^\+.*rk817_bat_reconcile_voltage(charger, charger->bat_info, bat_uv,' "$reconcile_patch"
