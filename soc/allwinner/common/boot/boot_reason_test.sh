#!/bin/sh
set -eu

axp_patch=$1
rk_patch=$2
FIXTURE=$(mktemp -d "${TMPDIR:-/tmp}/boot-reason-test.XXXXXX")
trap 'rm -rf "$FIXTURE"' EXIT

awk '
/^\+\/\* GIZLET_AXP717_BOOT_REASON_BEGIN \*\/$/ { inside = 1; next }
inside && /^\+\/\* GIZLET_AXP717_BOOT_REASON_END \*\/$/ { inside = 0; found = 1; exit }
inside && /^\+/ { print substr($0, 2) }
END { if (!found) exit 1 }
' "$axp_patch" > "$FIXTURE/axp717.inc.c"

awk '
/^\+\/\* GIZLET_RK8XX_BOOT_REASON_BEGIN \*\/$/ { inside = 1; next }
inside && /^\+\/\* GIZLET_RK8XX_BOOT_REASON_END \*\/$/ { inside = 0; found = 1; exit }
inside && /^\+/ { print substr($0, 2) }
END { if (!found) exit 1 }
' "$rk_patch" > "$FIXTURE/rk8xx.inc.c"

if [ ! -s "$FIXTURE/axp717.inc.c" ] || [ ! -s "$FIXTURE/rk8xx.inc.c" ]; then
    echo "FAIL: extracted boot-reason snippet is empty" >&2
    exit 1
fi

cat > "$FIXTURE/test.c" <<'EOF'
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "axp717.inc.c"
#include "rk8xx.inc.c"

static void expect_eq(const char *label, const char *got, const char *exp)
{
	if (strcmp(got, exp) != 0) {
		fprintf(stderr, "FAIL [%s]: got '%s', expected '%s'\n",
			label, got, exp);
		exit(1);
	}
}

int main(void)
{
	/* AXP717 / AXP2202 PWRON_STATUS (0x20) */
	expect_eq("axp-err", gizlet_classify_axp717_pwron(-1), "unknown");
	expect_eq("axp-zero", gizlet_classify_axp717_pwron(0x00), "reboot");
	expect_eq("axp-button", gizlet_classify_axp717_pwron(0x01), "button");
	expect_eq("axp-vbus", gizlet_classify_axp717_pwron(0x04), "charger");
	expect_eq("axp-charger", gizlet_classify_axp717_pwron(0x08), "charger");
	expect_eq("axp-vbus-and-charger", gizlet_classify_axp717_pwron(0x0c), "charger");
	expect_eq("axp-button-wins-over-vbus", gizlet_classify_axp717_pwron(0x05), "button");
	expect_eq("axp-irq-only", gizlet_classify_axp717_pwron(0x02), "unknown");
	expect_eq("axp-battery-insert", gizlet_classify_axp717_pwron(0x10), "unknown");

	/* RK817 / RK8xx ON_SOURCE (0xf5 / 0xae) */
	expect_eq("rk-err", gizlet_classify_rk8xx_on_source(-1), "unknown");
	expect_eq("rk-zero", gizlet_classify_rk8xx_on_source(0x00), "reboot");
	expect_eq("rk-pwron", gizlet_classify_rk8xx_on_source(0x80), "button");
	expect_eq("rk-plugin", gizlet_classify_rk8xx_on_source(0x40), "charger");
	expect_eq("rk-button-wins-over-plugin", gizlet_classify_rk8xx_on_source(0xc0), "button");
	expect_eq("rk-other", gizlet_classify_rk8xx_on_source(0x01), "unknown");

	printf("boot_reason_test: all cases passed\n");
	return 0;
}
EOF

cc -std=c99 -Wall -Wextra -Werror -O2 -I "$FIXTURE" "$FIXTURE/test.c" -o "$FIXTURE/test"
"$FIXTURE/test"
