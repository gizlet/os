#!/bin/sh
set -eu

codec_patch=$1
FIXTURE=$(mktemp -d "${TMPDIR:-/tmp}/rk817-codec-test.XXXXXX")
trap 'rm -rf "$FIXTURE"' EXIT

# Extract the verbatim pure C helpers from the shared Rockchip RK817 codec patch
# so this test compiles and executes the exact logic built into RK3326/RK3566.
awk '
/^\+\/\* GIZLET_RK817_CODEC_HELPERS_BEGIN \*\/$/ { inside = 1; next }
inside && /^\+\/\* GIZLET_RK817_CODEC_HELPERS_END \*\/$/ { inside = 0; found = 1; exit }
inside && /^\+/ { print substr($0, 2) }
END { if (!found) exit 1 }
' "$codec_patch" > "$FIXTURE/helpers.inc.c"

if [ ! -s "$FIXTURE/helpers.inc.c" ]; then
    echo "FAIL: extracted RK817 codec helper snippet is empty" >&2
    exit 1
fi

cat > "$FIXTURE/test.c" <<'EOF'
#include <errno.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>

typedef uint8_t u8;

#include "helpers.inc.c"

static void expect_int(const char *name, int got, int want)
{
	if (got != want) {
		fprintf(stderr, "FAIL %s: got=%d want=%d\n", name, got, want);
		exit(1);
	}
}

int main(void)
{
	u8 cfg0 = 0, cfg4 = 0, apll_cfg3 = 0, sr_val = 0;

	/* Legal DDAC register range (0x00..0x02 forbidden by RK817 datasheet). */
	expect_int("ddac-min-reg", RK817_DDAC_VOL_MIN_REG, 0x03);
	expect_int("ddac-max-reg", RK817_DDAC_VOL_MAX_REG, 0xff);
	expect_int("ddac-init-reg", RK817_DDAC_VOL_INIT_REG, 0x0a);
	if (RK817_DDAC_VOL_INIT_REG < RK817_DDAC_VOL_MIN_REG ||
	    RK817_DDAC_VOL_INIT_REG > RK817_DDAC_VOL_MAX_REG) {
		fprintf(stderr, "FAIL: init reg outside legal bounds\n");
		exit(1);
	}
	/* TLV bounds match 0x03 (-1.125 dB) .. 0xff (-95.625 dB) in 0.375 dB steps. */
	expect_int("ddac-min-cdb", RK817_DDAC_VOL_MIN_CDB, -9562);
	expect_int("ddac-max-cdb", RK817_DDAC_VOL_MAX_CDB, -112);

	/* Chip revision APLL selection matching Rockchip vendor driver. */
	rk817_apll_cfg_for_chip_ver(0x00, &cfg0, &cfg4);
	expect_int("chip-v0-cfg0", cfg0, 0x0c);
	expect_int("chip-v0-cfg4", cfg4, 0x95);

	rk817_apll_cfg_for_chip_ver(0x04, &cfg0, &cfg4);
	expect_int("chip-v4-cfg0", cfg0, 0x0c);
	expect_int("chip-v4-cfg4", cfg4, 0x95);

	rk817_apll_cfg_for_chip_ver(0x05, &cfg0, &cfg4);
	expect_int("chip-v5-cfg0", cfg0, 0x04);
	expect_int("chip-v5-cfg4", cfg4, 0xa5);

	rk817_apll_cfg_for_chip_ver(0x09, &cfg0, &cfg4);
	expect_int("chip-v9-cfg0", cfg0, 0x04);
	expect_int("chip-v9-cfg4", cfg4, 0xa5);

	/* Sample-rate divider table. */
	expect_int("rate-8000-ok", rk817_rate_cfg(8000, &apll_cfg3, &sr_val), 0);
	expect_int("rate-8000-cfg3", apll_cfg3, 0x03);
	expect_int("rate-8000-sr", sr_val, 0x00);

	expect_int("rate-16000-ok", rk817_rate_cfg(16000, &apll_cfg3, &sr_val), 0);
	expect_int("rate-16000-cfg3", apll_cfg3, 0x06);
	expect_int("rate-16000-sr", sr_val, 0x01);

	expect_int("rate-32000-ok", rk817_rate_cfg(32000, &apll_cfg3, &sr_val), 0);
	expect_int("rate-32000-cfg3", apll_cfg3, 0x0c);
	expect_int("rate-32000-sr", sr_val, 0x02);

	expect_int("rate-44100-ok", rk817_rate_cfg(44100, &apll_cfg3, &sr_val), 0);
	expect_int("rate-44100-cfg3", apll_cfg3, 0x0c);
	expect_int("rate-44100-sr", sr_val, 0x02);

	expect_int("rate-48000-ok", rk817_rate_cfg(48000, &apll_cfg3, &sr_val), 0);
	expect_int("rate-48000-cfg3", apll_cfg3, 0x0c);
	expect_int("rate-48000-sr", sr_val, 0x02);

	expect_int("rate-96000-ok", rk817_rate_cfg(96000, &apll_cfg3, &sr_val), 0);
	expect_int("rate-96000-cfg3", apll_cfg3, 0x18);
	expect_int("rate-96000-sr", sr_val, 0x03);

	expect_int("rate-unsupported", rk817_rate_cfg(22050, &apll_cfg3, &sr_val), -EINVAL);
	expect_int("rate-zero", rk817_rate_cfg(0, &apll_cfg3, &sr_val), -EINVAL);

	printf("rk817_codec_test: all cases passed\n");
	return 0;
}
EOF

cc -std=c99 -Wall -Wextra -Werror -O2 -I "$FIXTURE" "$FIXTURE/test.c" -o "$FIXTURE/test"
"$FIXTURE/test"

# Verify critical register and DAPM wiring stays intact in the patch.
grep -q '^\+.*RK817_DDAC_VOL_MIN_REG,' "$codec_patch"
grep -q '^\+.*RK817_DDAC_VOL_MAX_REG, 1, rk817_dac_vol_tlv' "$codec_patch"
grep -q '^\+.*SND_SOC_DAPM_SUPPLY("Class D Auto Restart", RK817_CODEC_ACLASSD_CFG2, 7, 0' "$codec_patch"
grep -q '^\+.*{"SPK DAC", NULL, "Class D Auto Restart"}' "$codec_patch"
grep -q '^\+.*RK817_HP_ANTIPOP_ENABLE' "$codec_patch"
grep -q '^\+.*rk817_hp_cp_event, SND_SOC_DAPM_POST_PMU' "$codec_patch"
grep -q '^\+.*regmap_read(rk808->regmap, RK817_ID_LSB,' "$codec_patch"
grep -q '^\+.*rk817_restart_active_dig_clk_and_apll(' "$codec_patch"
