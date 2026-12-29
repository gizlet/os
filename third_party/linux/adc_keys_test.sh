#!/bin/sh
set -eu

patch=$1
FIXTURE=$(mktemp -d "${TMPDIR:-/tmp}/adc-keys-test.XXXXXX")
trap 'rm -rf "$FIXTURE"' EXIT

# Extract the verbatim matcher block from adc-keys-press-tolerance.patch so this
# test compiles and executes the exact C code built into the RK3326 kernel.
awk '
/^\+\/\* GIZLET_ADC_KEYS_MATCH_BEGIN \*\/$/ { inside = 1; next }
inside && /^\+\/\* GIZLET_ADC_KEYS_MATCH_END \*\/$/ { inside = 0; found = 1; exit }
inside && /^\+/ { print substr($0, 2) }
END { if (!found) exit 1 }
' "$patch" > "$FIXTURE/match.inc.c"

if [ ! -s "$FIXTURE/match.inc.c" ]; then
    echo "FAIL: extracted adc-keys matcher snippet is empty" >&2
    exit 1
fi

cat > "$FIXTURE/test.c" <<'EOF'
#include <limits.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>

typedef uint32_t u32;
typedef uint64_t u64;
typedef int64_t s64;

struct adc_keys_button {
	u32 voltage;
	u32 keycode;
};

#include "match.inc.c"

#define KEY_MUTE	113
#define KEY_VOLUMEDOWN	114
#define KEY_VOLUMEUP	115

static void expect_code(const char *name, const struct adc_keys_button *map,
			u32 num_keys, u32 keyup_mv, u32 tol_mv, int value_mv,
			u32 want)
{
	u32 got = adc_keys_match_keycode(map, num_keys, keyup_mv, tol_mv,
					 value_mv);
	if (got != want) {
		fprintf(stderr,
			"FAIL %s: value=%d mV tol=%u mV got=%u want=%u\n",
			name, value_mv, tol_mv, got, want);
		exit(1);
	}
}

static void expect_u32(const char *name, u32 got, u32 want)
{
	if (got != want) {
		fprintf(stderr, "FAIL %s: got=%u want=%u\n", name, got, want);
		exit(1);
	}
}

int main(void)
{
	const struct adc_keys_button vol2[] = {
		{ .voltage = 15,  .keycode = KEY_VOLUMEUP },
		{ .voltage = 295, .keycode = KEY_VOLUMEDOWN },
	};
	const struct adc_keys_button vol3_max2[] = {
		{ .voltage = 15,  .keycode = KEY_VOLUMEUP },
		{ .voltage = 295, .keycode = KEY_VOLUMEDOWN },
		{ .voltage = 800, .keycode = KEY_MUTE },
	};
	const struct adc_keys_button near_keyup[] = {
		{ .voltage = 500, .keycode = KEY_VOLUMEDOWN },
	};
	const u32 def_tol = ADC_KEYS_DEFAULT_TOLERANCE_MV;

	/* Microvolt-to-millivolt tolerance conversion */
	expect_u32("tol-zero-disables", adc_keys_tolerance_uv_to_mv(0), 0);
	expect_u32("tol-sub-mv-clamps-1", adc_keys_tolerance_uv_to_mv(1), 1);
	expect_u32("tol-999uv-clamps-1", adc_keys_tolerance_uv_to_mv(999), 1);
	expect_u32("tol-1000uv", adc_keys_tolerance_uv_to_mv(1000), 1);
	expect_u32("tol-125mv", adc_keys_tolerance_uv_to_mv(125000), 125);

	/* 2-button clone boards (K36, R36S-V20, G80CA, R36S-V12) */
	expect_code("vol2-zero-mv", vol2, 2, 1800, def_tol, 0, KEY_VOLUMEUP);
	expect_code("vol2-neg-noise", vol2, 2, 1800, def_tol, -5, KEY_VOLUMEUP);
	expect_code("vol2-volup-center", vol2, 2, 1800, def_tol, 15, KEY_VOLUMEUP);
	expect_code("vol2-volup-hi-edge", vol2, 2, 1800, def_tol, 140, KEY_VOLUMEUP);
	expect_code("vol2-guard-low", vol2, 2, 1800, def_tol, 141, 0);
	expect_code("vol2-guard-mid", vol2, 2, 1800, def_tol, 155, 0);
	expect_code("vol2-guard-hi", vol2, 2, 1800, def_tol, 169, 0);
	expect_code("vol2-voldown-lo-edge", vol2, 2, 1800, def_tol, 170, KEY_VOLUMEDOWN);
	expect_code("vol2-voldown-center", vol2, 2, 1800, def_tol, 295, KEY_VOLUMEDOWN);
	expect_code("vol2-voldown-hi-edge", vol2, 2, 1800, def_tol, 420, KEY_VOLUMEDOWN);
	expect_code("vol2-deadband-start", vol2, 2, 1800, def_tol, 421, 0);
	/* Sagging idle pull-up near old 1047.5 mV midpoint (K36 adc2=598) */
	expect_code("vol2-k36-sag-below-mid", vol2, 2, 1800, def_tol, 1040, 0);
	expect_code("vol2-k36-sag-at-mid", vol2, 2, 1800, def_tol, 1047, 0);
	expect_code("vol2-k36-sag-adc598", vol2, 2, 1800, def_tol, 1051, 0);
	/* Normal board idle (adc2=1020) */
	expect_code("vol2-normal-idle", vol2, 2, 1800, def_tol, 1793, 0);
	expect_code("vol2-above-keyup", vol2, 2, 1800, def_tol, 1820, 0);

	/* 3-button R36MAX2 (Vol+ 15 mV, Vol- 295 mV, Mute 800 mV) */
	expect_code("max2-volup", vol3_max2, 3, 1800, def_tol, 15, KEY_VOLUMEUP);
	expect_code("max2-voldown", vol3_max2, 3, 1800, def_tol, 295, KEY_VOLUMEDOWN);
	expect_code("max2-mid-deadband-lo", vol3_max2, 3, 1800, def_tol, 421, 0);
	expect_code("max2-mid-deadband-hi", vol3_max2, 3, 1800, def_tol, 674, 0);
	expect_code("max2-mute-lo-edge", vol3_max2, 3, 1800, def_tol, 675, KEY_MUTE);
	expect_code("max2-mute-center", vol3_max2, 3, 1800, def_tol, 800, KEY_MUTE);
	expect_code("max2-mute-hi-edge", vol3_max2, 3, 1800, def_tol, 925, KEY_MUTE);
	expect_code("max2-above-mute-deadband", vol3_max2, 3, 1800, def_tol, 926, 0);
	expect_code("max2-k36-sag-ignored", vol3_max2, 3, 1800, def_tol, 1051, 0);
	expect_code("max2-normal-idle", vol3_max2, 3, 1800, def_tol, 1793, 0);

	/* keyup still wins when closer than press_tolerance */
	expect_code("near-keyup-pressed", near_keyup, 1, 600, def_tol, 540, KEY_VOLUMEDOWN);
	expect_code("near-keyup-released", near_keyup, 1, 600, def_tol, 560, 0);

	/* Tolerance 0 disables the cap and preserves mainline nearest-neighbor */
	expect_code("disabled-cap-below-mid", vol2, 2, 1800, 0, 1047, KEY_VOLUMEDOWN);
	expect_code("disabled-cap-above-mid", vol2, 2, 1800, 0, 1048, 0);

	/* Extreme signed/unsigned values never overflow */
	expect_code("extreme-int-min", vol2, 2, 1800, def_tol, INT_MIN, 0);
	expect_code("extreme-int-max", vol2, 2, 1800, def_tol, INT_MAX, 0);
	expect_code("empty-keymap", vol2, 0, 1800, def_tol, 15, 0);

	printf("adc_keys_test: all cases passed\n");
	return 0;
}
EOF

cc -std=c99 -Wall -Wextra -Werror -O2 -I "$FIXTURE" "$FIXTURE/test.c" -o "$FIXTURE/test"
"$FIXTURE/test"
