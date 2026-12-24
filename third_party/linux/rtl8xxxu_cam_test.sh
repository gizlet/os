#!/bin/sh
set -eu

patch=$1
FIXTURE=$(mktemp -d "${TMPDIR:-/tmp}/rtl8xxxu-cam-test.XXXXXX")
trap 'rm -rf "$FIXTURE"' EXIT

# Extract the verbatim CAM allocator from rtl8xxxu-reserve-default-key-cam-slots.patch
# so this test compiles and executes the exact C code built into all SoC kernels.
awk '
/^\+\/\* GIZLET_RTL8XXXU_CAM_ALLOC_BEGIN \*\/$/ { inside = 1; next }
inside && /^\+\/\* GIZLET_RTL8XXXU_CAM_ALLOC_END \*\/$/ { inside = 0; found = 1; exit }
inside && /^\+/ { print substr($0, 2) }
END { if (!found) exit 1 }
' "$patch" > "$FIXTURE/alloc.inc.c"

if [ ! -s "$FIXTURE/alloc.inc.c" ]; then
    echo "FAIL: extracted rtl8xxxu CAM allocator snippet is empty" >&2
    exit 1
fi

cat > "$FIXTURE/test.c" <<'EOF'
#include <errno.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef uint8_t u8;

#define RTL8XXXU_MAX_SEC_CAM_NUM	64

static bool test_bit(unsigned long nr, const unsigned long *addr)
{
	return (addr[0] & (1UL << nr)) != 0;
}

static void set_bit(unsigned long nr, unsigned long *addr)
{
	addr[0] |= (1UL << nr);
}

static void clear_bit(unsigned long nr, unsigned long *addr)
{
	addr[0] &= ~(1UL << nr);
}

static unsigned long find_next_zero_bit(const unsigned long *addr,
					unsigned long size,
					unsigned long offset)
{
	for (unsigned long i = offset; i < size; i++) {
		if (!test_bit(i, addr))
			return i;
	}
	return size;
}

#include "alloc.inc.c"

static void expect_int(const char *name, int got, int want)
{
	if (got != want) {
		fprintf(stderr, "FAIL %s: got=%d want=%d\n", name, got, want);
		exit(1);
	}
}

int main(void)
{
	unsigned long cam_map[1];
	int slot;

	/* 1. iwd STA association order: GTK (keyidx=1) BEFORE PTK (keyidx=0) */
	memset(cam_map, 0, sizeof(cam_map));
	slot = rtl8xxxu_alloc_sec_cam(cam_map, 32, false, false, 1);
	expect_int("iwd-gtk-1-slot", slot, 1);
	set_bit(slot, cam_map);

	slot = rtl8xxxu_alloc_sec_cam(cam_map, 32, true, false, 0);
	expect_int("iwd-ptk-0-slot", slot, 4);
	set_bit(slot, cam_map);

	/* 2. GTK rekey: keyidx=2 installed before keyidx=1 is removed */
	slot = rtl8xxxu_alloc_sec_cam(cam_map, 32, false, false, 2);
	expect_int("sta-gtk-rekey-2", slot, 2);
	set_bit(slot, cam_map);
	clear_bit(1, cam_map);

	/* Rekey back to keyidx=1 reuses slot 1 */
	slot = rtl8xxxu_alloc_sec_cam(cam_map, 32, false, false, 1);
	expect_int("sta-gtk-rekey-1", slot, 1);
	set_bit(slot, cam_map);

	/* 3. Concurrent second STA requesting occupied GTK keyidx=1 falls back */
	slot = rtl8xxxu_alloc_sec_cam(cam_map, 32, false, false, 1);
	expect_int("sta-second-vif-collision", slot, -ENOSPC);

	/* 4. Concurrent AP mode allocates both GTK and client PTK from slots >= 4 */
	slot = rtl8xxxu_alloc_sec_cam(cam_map, 32, false, true, 1);
	expect_int("ap-gtk-avoids-default-slots", slot, 5);
	set_bit(slot, cam_map);

	slot = rtl8xxxu_alloc_sec_cam(cam_map, 32, true, true, 0);
	expect_int("ap-client-ptk-slot", slot, 6);
	set_bit(slot, cam_map);

	/* 5. wpa_supplicant order: PTK (keyidx=0) before GTK (keyidx=2) */
	memset(cam_map, 0, sizeof(cam_map));
	slot = rtl8xxxu_alloc_sec_cam(cam_map, 32, true, false, 0);
	expect_int("wpa-ptk-slot", slot, 4);
	set_bit(slot, cam_map);

	slot = rtl8xxxu_alloc_sec_cam(cam_map, 32, false, false, 2);
	expect_int("wpa-gtk-2-slot", slot, 2);
	set_bit(slot, cam_map);

	/* 6. WEP default keys 0..3 map directly to slots 0..3 */
	memset(cam_map, 0, sizeof(cam_map));
	for (u8 idx = 0; idx < 4; idx++) {
		slot = rtl8xxxu_alloc_sec_cam(cam_map, 16, false, false, idx);
		expect_int("wep-default-key", slot, idx);
		set_bit(slot, cam_map);
	}
	expect_int("invalid-keyidx-4",
		   rtl8xxxu_alloc_sec_cam(cam_map, 16, false, false, 4),
		   -EOPNOTSUPP);

	/* 7. CAM full (RTL8188FU has 16 entries: slots 4..15 = 12 dynamic slots) */
	memset(cam_map, 0, sizeof(cam_map));
	for (int expected = 4; expected < 16; expected++) {
		slot = rtl8xxxu_alloc_sec_cam(cam_map, 16, true, true, 0);
		expect_int("cam-fill-16", slot, expected);
		set_bit(slot, cam_map);
	}
	expect_int("cam-full-16-enospc",
		   rtl8xxxu_alloc_sec_cam(cam_map, 16, true, true, 0),
		   -ENOSPC);
	/* Even when pairwise slots 4..15 are full, STA default slot 1 stays free */
	expect_int("cam-default-slot-still-free",
		   rtl8xxxu_alloc_sec_cam(cam_map, 16, false, false, 1),
		   1);

	/* 8. Upper bound clamped to RTL8XXXU_MAX_SEC_CAM_NUM (64) */
	memset(cam_map, 0, sizeof(cam_map));
	for (int expected = 4; expected < 64; expected++) {
		slot = rtl8xxxu_alloc_sec_cam(cam_map, 128, true, false, 0);
		expect_int("cam-clamp-64", slot, expected);
		set_bit(slot, cam_map);
	}
	expect_int("cam-clamp-64-full",
		   rtl8xxxu_alloc_sec_cam(cam_map, 128, true, false, 0),
		   -ENOSPC);

	printf("rtl8xxxu_cam_test: all cases passed\n");
	return 0;
}
EOF

cc -std=c99 -Wall -Wextra -Werror -O2 -I "$FIXTURE" "$FIXTURE/test.c" -o "$FIXTURE/test"
"$FIXTURE/test"
