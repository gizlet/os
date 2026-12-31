#!/bin/sh
set -eu

patch=$1
FIXTURE=$(mktemp -d "${TMPDIR:-/tmp}/dwc2-vbus-suspend-test.XXXXXX")
trap 'rm -rf "$FIXTURE"' EXIT

# Extract the verbatim host-suspend/resume VBUS helpers from
# dwc2-host-suspend-preserve-vbus.patch so this test compiles and executes the
# exact C predicates built into the RK3326 kernel.
awk '
/^\+\/\* GIZLET_DWC2_HOST_VBUS_BEGIN \*\/$/ { inside = 1; next }
inside && /^\+\/\* GIZLET_DWC2_HOST_VBUS_END \*\/$/ { inside = 0; found = 1; exit }
inside && /^\+/ { print substr($0, 2) }
END { if (!found) exit 1 }
' "$patch" > "$FIXTURE/vbus.inc.c"

if [ ! -s "$FIXTURE/vbus.inc.c" ]; then
    echo "FAIL: extracted dwc2 host VBUS helper snippet is empty" >&2
    exit 1
fi

# Verify both call-site wiring invariants remain present in the patch.
grep -Fq 'goto skip_power_saving;' "$patch"
grep -Fq 'return dwc2_vbus_supply_init(hsotg);' "$patch"

cat > "$FIXTURE/test.c" <<'EOF'
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>

#define DWC2_POWER_DOWN_PARAM_NONE		0
#define DWC2_POWER_DOWN_PARAM_PARTIAL		1
#define DWC2_POWER_DOWN_PARAM_HIBERNATION	2

#include "vbus.inc.c"

static void expect_bool(const char *name, bool got, bool want)
{
	if (got != want) {
		fprintf(stderr, "FAIL %s: got=%d want=%d\n",
			name, got ? 1 : 0, want ? 1 : 0);
		exit(1);
	}
}

int main(void)
{
	/*
	 * Rockchip dwc2_set_rk_params() uses POWER_DOWN_PARAM_NONE +
	 * no_clock_gating = true: no lower power state is entered in
	 * _dwc2_hcd_suspend(), so VBUS and PHY must stay active.
	 */
	expect_bool("rk-none-no-clk-gating",
		    dwc2_hcd_suspend_skip_power_saving(DWC2_POWER_DOWN_PARAM_NONE, true),
		    true);

	/* When clock gating or hardware power-down IS active, keep normal path. */
	expect_bool("none-with-clk-gating",
		    dwc2_hcd_suspend_skip_power_saving(DWC2_POWER_DOWN_PARAM_NONE, false),
		    false);
	expect_bool("partial-no-clk-gating",
		    dwc2_hcd_suspend_skip_power_saving(DWC2_POWER_DOWN_PARAM_PARTIAL, true),
		    false);
	expect_bool("partial-with-clk-gating",
		    dwc2_hcd_suspend_skip_power_saving(DWC2_POWER_DOWN_PARAM_PARTIAL, false),
		    false);
	expect_bool("hibernation-no-clk-gating",
		    dwc2_hcd_suspend_skip_power_saving(DWC2_POWER_DOWN_PARAM_HIBERNATION, true),
		    false);
	expect_bool("hibernation-with-clk-gating",
		    dwc2_hcd_suspend_skip_power_saving(DWC2_POWER_DOWN_PARAM_HIBERNATION, false),
		    false);

	/*
	 * On _dwc2_hcd_resume() with HPRT0_CONNSTS set, only re-enable vbus-supply
	 * when the regulator exists, is currently disabled, and port power
	 * (HPRT0_PWR) is active.
	 */
	expect_bool("resume-restore-needed",
		    dwc2_hcd_resume_restore_vbus(true, false, true),
		    true);
	expect_bool("resume-already-enabled",
		    dwc2_hcd_resume_restore_vbus(true, true, true),
		    false);
	expect_bool("resume-port-unpowered",
		    dwc2_hcd_resume_restore_vbus(true, false, false),
		    false);
	expect_bool("resume-no-supply",
		    dwc2_hcd_resume_restore_vbus(false, false, true),
		    false);
	expect_bool("resume-all-false",
		    dwc2_hcd_resume_restore_vbus(false, false, false),
		    false);
	expect_bool("resume-enabled-but-unpowered",
		    dwc2_hcd_resume_restore_vbus(true, true, false),
		    false);

	printf("dwc2_vbus_suspend_test: all cases passed\n");
	return 0;
}
EOF

cc -std=c11 -Wall -Wextra -Werror -O2 -I "$FIXTURE" "$FIXTURE/test.c" -o "$FIXTURE/test"
"$FIXTURE/test"
