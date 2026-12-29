#!/bin/sh
set -eu

patch=$1
FIXTURE=$(mktemp -d "${TMPDIR:-/tmp}/rk915-sdio-test.XXXXXX")
trap 'rm -rf "$FIXTURE"' EXIT

# Extract the verbatim CIS size/version check from rk915-sdio.patch so this
# test compiles and executes the exact C code built into the RK3326 kernel.
awk '
/^\+[[:space:]]*\/\* GIZLET_RK915_CIS_BEGIN \*\/$/ { inside = 1; next }
inside && /^\+[[:space:]]*\/\* GIZLET_RK915_CIS_END \*\/$/ { inside = 0; found = 1; exit }
inside && /^\+/ { print substr($0, 2) }
END { if (!found) exit 1 }
' "$patch" > "$FIXTURE/cis.inc.c"

if [ ! -s "$FIXTURE/cis.inc.c" ]; then
    echo "FAIL: extracted RK915 CIS snippet is empty" >&2
    exit 1
fi

cat > "$FIXTURE/test.c" <<'EOF'
#include <errno.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>

#define SDIO_SDIO_REV_1_00 0
#define SDIO_SDIO_REV_1_10 1
#define SDIO_SDIO_REV_2_00 2
#define MMC_CAP2_RK915_SDIO (1U << 29)
#define HZ_MS 1000U
#define jiffies_to_msecs(x) (x)
#define HZ HZ_MS

struct mmc_host {
	uint32_t caps2;
};

struct sdio_cccr {
	unsigned sdio_vsn;
};

struct mmc_card {
	struct mmc_host *host;
	struct sdio_cccr cccr;
};

struct sdio_func {
	struct mmc_card *card;
	unsigned max_blksize;
	unsigned enable_timeout;
};

static const char *mmc_hostname(struct mmc_host *host)
{
	(void)host;
	return "mmc2";
}

#define pr_warn(fmt, arg) do { (void)(fmt); (void)(arg); } while (0)

static int cistpl_funce_func_test(struct mmc_card *card, struct sdio_func *func,
				  const unsigned char *buf, unsigned size)
{
	unsigned vsn;
	unsigned min_size;

	if (!func)
		return -EINVAL;

	vsn = func->card->cccr.sdio_vsn;
	min_size = (vsn == SDIO_SDIO_REV_1_00) ? 28 : 42;

#include "cis.inc.c"

	func->max_blksize = buf[12] | (buf[13] << 8);
	if (vsn > SDIO_SDIO_REV_1_00)
		func->enable_timeout = (buf[28] | (buf[29] << 8)) * 10;
	else
		func->enable_timeout = jiffies_to_msecs(HZ);

	return 0;
}

static void check(const char *name, uint32_t caps2, unsigned vsn, unsigned size,
		  int want_rc, unsigned want_blk, unsigned want_timeout)
{
	struct mmc_host host = { .caps2 = caps2 };
	struct mmc_card card = { .host = &host, .cccr = { .sdio_vsn = vsn } };
	struct sdio_func func = { .card = &card };
	unsigned char buf[42] = { 0 };
	int rc;

	buf[12] = 0x00;
	buf[13] = 0x02; /* 512 */
	buf[28] = 0x05;
	buf[29] = 0x00; /* 50 ms */

	rc = cistpl_funce_func_test(&card, &func, buf, size);
	if (rc != want_rc) {
		fprintf(stderr, "FAIL %s: rc=%d want=%d\n", name, rc, want_rc);
		exit(1);
	}
	if (rc == 0) {
		if (func.max_blksize != want_blk || func.enable_timeout != want_timeout) {
			fprintf(stderr,
				"FAIL %s: blk=%u timeout=%u want blk=%u timeout=%u\n",
				name, func.max_blksize, func.enable_timeout,
				want_blk, want_timeout);
			exit(1);
		}
	}
}

int main(void)
{
	/* RK915 opt-in host: reject tuples shorter than 14 bytes, accept 14+ without reading timeout bytes */
	check("rk915-len-0", MMC_CAP2_RK915_SDIO, SDIO_SDIO_REV_1_10, 0, -EINVAL, 0, 0);
	check("rk915-len-13", MMC_CAP2_RK915_SDIO, SDIO_SDIO_REV_1_10, 13, -EINVAL, 0, 0);
	check("rk915-len-13-v10", MMC_CAP2_RK915_SDIO, SDIO_SDIO_REV_1_00, 13, -EINVAL, 0, 0);
	check("rk915-len-14-v10", MMC_CAP2_RK915_SDIO, SDIO_SDIO_REV_1_00, 14, 0, 512, HZ_MS);
	check("rk915-len-14-v11", MMC_CAP2_RK915_SDIO, SDIO_SDIO_REV_1_10, 14, 0, 512, HZ_MS);
	check("rk915-len-14-v20", MMC_CAP2_RK915_SDIO, SDIO_SDIO_REV_2_00, 14, 0, 512, HZ_MS);
	check("rk915-len-20-v20", MMC_CAP2_RK915_SDIO, SDIO_SDIO_REV_2_00, 20, 0, 512, HZ_MS);
	check("rk915-len-42-v20", MMC_CAP2_RK915_SDIO, SDIO_SDIO_REV_2_00, 42, 0, 512, HZ_MS);

	/* Standard hosts without MMC_CAP2_RK915_SDIO keep mainline SDIO CIS validation */
	check("std-v10-len-14", 0, SDIO_SDIO_REV_1_00, 14, -EINVAL, 0, 0);
	check("std-v10-len-27", 0, SDIO_SDIO_REV_1_00, 27, -EINVAL, 0, 0);
	check("std-v10-len-28", 0, SDIO_SDIO_REV_1_00, 28, 0, 512, HZ_MS);
	check("std-v11-len-14", 0, SDIO_SDIO_REV_1_10, 14, -EINVAL, 0, 0);
	check("std-v11-len-27", 0, SDIO_SDIO_REV_1_10, 27, -EINVAL, 0, 0);
	check("std-v11-len-28-broken", 0, SDIO_SDIO_REV_1_10, 28, 0, 512, HZ_MS);
	check("std-v11-len-41", 0, SDIO_SDIO_REV_1_10, 41, -EINVAL, 0, 0);
	check("std-v11-len-42", 0, SDIO_SDIO_REV_1_10, 42, 0, 512, 50);
	check("std-v20-len-28", 0, SDIO_SDIO_REV_2_00, 28, -EINVAL, 0, 0);
	check("std-v20-len-41", 0, SDIO_SDIO_REV_2_00, 41, -EINVAL, 0, 0);
	check("std-v20-len-42", 0, SDIO_SDIO_REV_2_00, 42, 0, 512, 50);

	printf("rk915_sdio_test: all cases passed\n");
	return 0;
}
EOF

cc -std=c99 -Wall -Wextra -Werror -O2 -I "$FIXTURE" "$FIXTURE/test.c" -o "$FIXTURE/test"
"$FIXTURE/test"
