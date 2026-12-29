#!/bin/sh
set -eu

patch=$1
FIXTURE=$(mktemp -d "${TMPDIR:-/tmp}/hci-h5-retry-test.XXXXXX")
trap 'rm -rf "$FIXTURE"' EXIT

# Extract the verbatim H5 init-sync step helper from hci-h5-init-sync-retry.patch
# so this test compiles and exercises the exact C state machine built into kernels.
awk '
/^\+\/\* GIZLET_H5_SYNC_RETRY_BEGIN \*\/$/ { inside = 1; next }
inside && /^\+\/\* GIZLET_H5_SYNC_RETRY_END \*\/$/ { inside = 0; found = 1; exit }
inside && /^\+/ { print substr($0, 2) }
END { if (!found) exit 1 }
' "$patch" > "$FIXTURE/retry.inc.c"

if [ ! -s "$FIXTURE/retry.inc.c" ]; then
    echo "FAIL: extracted hci_h5 init-sync helper is empty" >&2
    exit 1
fi

cat > "$FIXTURE/test.c" <<'EOF'
#include <stdio.h>
#include <stdlib.h>

#include "retry.inc.c"

static void expect_int(const char *name, int got, int want)
{
	if (got != want) {
		fprintf(stderr, "FAIL %s: got=%d want=%d\n", name, got, want);
		exit(1);
	}
}

int main(void)
{
	unsigned int sync_ticks = 0;
	unsigned int retries = 0;

	/* Four reset attempts, each triggered on tick 20 (~2 s). */
	for (unsigned int attempt = 0; attempt < H5_MAX_INIT_RETRIES; attempt++) {
		for (unsigned int tick = 1; tick < H5_SYNC_RETRY_TICKS; tick++) {
			expect_int("continue-before-threshold",
				   h5_init_sync_step(&sync_ticks, retries),
				   H5_SYNC_CONTINUE);
			expect_int("ticks-increment", sync_ticks, tick);
		}
		expect_int("reset-at-threshold",
			   h5_init_sync_step(&sync_ticks, retries),
			   H5_SYNC_RESET_CONTROLLER);
		expect_int("ticks-reset-to-zero", sync_ticks, 0);
		retries++;
	}

	/* After the 4th reset, exhaust once on tick 20 and stay quiet afterwards. */
	for (unsigned int tick = 1; tick < H5_SYNC_RETRY_TICKS; tick++) {
		expect_int("final-attempt-continue",
			   h5_init_sync_step(&sync_ticks, retries),
			   H5_SYNC_CONTINUE);
	}
	expect_int("exhausted-once",
		   h5_init_sync_step(&sync_ticks, retries),
		   H5_SYNC_EXHAUSTED);

	/* Subsequent ticks must neither trigger another reset nor re-log exhausted nor wrap. */
	for (int extra = 0; extra < 100; extra++) {
		expect_int("quiet-after-exhausted",
			   h5_init_sync_step(&sync_ticks, retries),
			   H5_SYNC_CONTINUE);
		expect_int("ticks-clamped", sync_ticks, H5_SYNC_RETRY_TICKS + 1);
	}

	printf("hci_h5_retry_test: all cases passed\n");
	return 0;
}
EOF

cc -std=c99 -Wall -Wextra -Werror -O2 -I "$FIXTURE" "$FIXTURE/test.c" -o "$FIXTURE/test"
"$FIXTURE/test"

# Verify probe sync completion wait and shutdown callback stay wired in the patch.
grep -q '^\+.*wait_for_completion_timeout(&h5->init_sync_done,' "$patch"
grep -q '^\+.*\.shutdown = h5_serdev_shutdown,' "$patch"
