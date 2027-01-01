#!/bin/sh
set -eu

src=$1
FIXTURE=$(mktemp -d "${TMPDIR:-/tmp}/leds-anbernic-h700-test.XXXXXX")
trap 'rm -rf "$FIXTURE"' EXIT

# Static contract checks on leds-anbernic-h700.c:
# 1. Must register serdev_device_write_wakeup so serdev_device_write() wakes cleanly.
if ! grep -q '\.write_wakeup = serdev_device_write_wakeup' "$src"; then
    echo "FAIL: leds-anbernic-h700.c must wire serdev_device_write_wakeup" >&2
    exit 1
fi
# 2. Must use non-blocking brightness_set with coalescing delayed_work.
if ! grep -q '\.brightness_set = anbernic_rgb_brightness_set' "$src" ||
   ! grep -q 'mod_delayed_work' "$src" ||
   ! grep -q 'cancel_delayed_work_sync' "$src"; then
    echo "FAIL: leds-anbernic-h700.c must use non-blocking brightness_set + delayed_work" >&2
    exit 1
fi
# 3. Must implement sleep PM ops and shutdown callback to cut PI7 reliably.
if ! grep -q 'DEFINE_SIMPLE_DEV_PM_OPS' "$src" ||
   ! grep -q 'pm_sleep_ptr(&anbernic_rgb_pm_ops)' "$src" ||
   ! grep -q '\.shutdown = anbernic_rgb_shutdown' "$src"; then
    echo "FAIL: leds-anbernic-h700.c must register sleep PM ops and shutdown hook" >&2
    exit 1
fi
# 4. Must register multicolor LED classdevs via devm_led_classdev_multicolor_register_ext.
if ! grep -q 'devm_led_classdev_multicolor_register_ext' "$src"; then
    echo "FAIL: leds-anbernic-h700.c must use devm_led_classdev_multicolor_register_ext" >&2
    exit 1
fi

# Extract verbatim pure C protocol/zone-packing logic from leds-anbernic-h700.c
# so host tests exercise the exact C code compiled into the H700 kernel.
awk '
/^\/\* GIZLET_ANBERNIC_RGB_LOGIC_BEGIN \*\/$/ { inside = 1; next }
inside && /^\/\* GIZLET_ANBERNIC_RGB_LOGIC_END \*\/$/ { inside = 0; found = 1; exit }
inside { print }
END { if (!found) exit 1 }
' "$src" > "$FIXTURE/logic.inc.c"

if [ ! -s "$FIXTURE/logic.inc.c" ]; then
    echo "FAIL: extracted leds-anbernic-h700 logic snippet is empty" >&2
    exit 1
fi

cat > "$FIXTURE/test.c" <<'EOF'
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef uint8_t u8;
typedef uint16_t u16;
typedef uint32_t u32;

#include "logic.inc.c"

static void expect_size(const char *name, size_t got, size_t want)
{
	if (got != want) {
		fprintf(stderr, "FAIL %s: got=%zu want=%zu\n", name, got, want);
		exit(1);
	}
}

static void expect_u8(const char *name, u8 got, u8 want)
{
	if (got != want) {
		fprintf(stderr, "FAIL %s: got=0x%02x want=0x%02x\n", name, got, want);
		exit(1);
	}
}

static void expect_bool(const char *name, bool got, bool want)
{
	if (got != want) {
		fprintf(stderr, "FAIL %s: got=%d want=%d\n", name, got, want);
		exit(1);
	}
}

int main(void)
{
	u8 frame[ANBERNIC_RGB_FRAME_LONG_LEN];
	u16 mask = 0;

	/* 1. DT zone range & overlap validation */
	expect_bool("dual-right-0..7", anbernic_rgb_zone_range_valid(0, 8, &mask), true);
	expect_bool("dual-left-8..15", anbernic_rgb_zone_range_valid(8, 8, &mask), true);
	expect_bool("overlap-rejected", anbernic_rgb_zone_range_valid(4, 4, &mask), false);

	mask = 0;
	expect_bool("single-0..15", anbernic_rgb_zone_range_valid(0, 16, &mask), true);
	expect_bool("zero-count-rejected", anbernic_rgb_zone_range_valid(0, 0, &mask), false);
	mask = 0;
	expect_bool("oob-rejected", anbernic_rgb_zone_range_valid(12, 8, &mask), false);

	/* 2. Off frame format: [1, 0, 0..0, 1] */
	anbernic_rgb_build_off_frame(frame);
	expect_u8("off-cmd", frame[0], 1);
	expect_u8("off-bri", frame[1], 0);
	expect_u8("off-csum", frame[50], 1);
	for (size_t i = 2; i < 50; i++)
		expect_u8("off-zero", frame[i], 0);

	/* 3. All zones brightness=0 returns len 0 regardless of effect */
	{
		struct anbernic_rgb_zone_state zones[2] = {
			{ .start = 0, .count = 8, .brightness = 0, .r = 0, .g = 0, .b = 0 },
			{ .start = 8, .count = 8, .brightness = 0, .r = 0, .g = 0, .b = 0 },
		};
		expect_size("all-off-solid",
			    anbernic_rgb_encode_frame(zones, 2, ANBERNIC_RGB_EFFECT_SOLID, 64, frame),
			    0);
		expect_size("all-off-rainbow",
			    anbernic_rgb_encode_frame(zones, 2, ANBERNIC_RGB_EFFECT_RAINBOW, 64, frame),
			    0);
	}

	/* 4. Uniform solid matches legacy 51-byte frame bit-for-bit:
	 * Cyan (0, 216, 255) at brightness 153 (60%):
	 * led_mc_calc_color_components gives eff = (0, 130, 153).
	 * Scaling back by 255 / 153 gives (0, 217, 255) within +/-1 rounding.
	 */
	{
		struct anbernic_rgb_zone_state zones[2] = {
			{ .start = 0, .count = 8, .brightness = 255, .r = 0, .g = 216, .b = 255 },
			{ .start = 8, .count = 8, .brightness = 255, .r = 0, .g = 216, .b = 255 },
		};
		size_t len = anbernic_rgb_encode_frame(zones, 2, ANBERNIC_RGB_EFFECT_SOLID, 64, frame);
		expect_size("uniform-solid-len", len, 51);
		expect_u8("uniform-solid-cmd", frame[0], 1);
		expect_u8("uniform-solid-bri", frame[1], 255);
		for (int i = 0; i < 16; i++) {
			expect_u8("uniform-r", frame[2 + i * 3], 0);
			expect_u8("uniform-g", frame[2 + i * 3 + 1], 216);
			expect_u8("uniform-b", frame[2 + i * 3 + 2], 255);
		}
		expect_u8("uniform-csum", frame[50], anbernic_rgb_checksum(frame, 50));
	}

	/* 5. Dual-zone independent control (ButtonTest ZoneByZone):
	 * Right ring (0..7) = Blue at 128 -> eff (0, 0, 128)
	 * Left ring (8..15) = Red at 255 -> eff (255, 0, 0)
	 * global_bri = 255, Right slots = (0, 0, 128), Left slots = (255, 0, 0).
	 */
	{
		struct anbernic_rgb_zone_state zones[2] = {
			{ .start = 0, .count = 8, .brightness = 128, .r = 0, .g = 0, .b = 128 },
			{ .start = 8, .count = 8, .brightness = 255, .r = 255, .g = 0, .b = 0 },
		};
		size_t len = anbernic_rgb_encode_frame(zones, 2, ANBERNIC_RGB_EFFECT_SOLID, 64, frame);
		expect_size("dual-zone-len", len, 51);
		expect_u8("dual-zone-bri", frame[1], 255);
		for (int i = 0; i < 8; i++) {
			expect_u8("right-r", frame[2 + i * 3], 0);
			expect_u8("right-g", frame[2 + i * 3 + 1], 0);
			expect_u8("right-b", frame[2 + i * 3 + 2], 128);
		}
		for (int i = 8; i < 16; i++) {
			expect_u8("left-r", frame[2 + i * 3], 255);
			expect_u8("left-g", frame[2 + i * 3 + 1], 0);
			expect_u8("left-b", frame[2 + i * 3 + 2], 0);
		}
		expect_u8("dual-zone-csum", frame[50], anbernic_rgb_checksum(frame, 50));
	}

	/* 6. Single-zone lit while sibling zone is off (ZoneByZone):
	 * Right ring (0..7) = OFF, Left ring (8..15) = Green (0, 255, 0) at 255.
	 */
	{
		struct anbernic_rgb_zone_state zones[2] = {
			{ .start = 0, .count = 8, .brightness = 0, .r = 0, .g = 0, .b = 0 },
			{ .start = 8, .count = 8, .brightness = 255, .r = 0, .g = 255, .b = 0 },
		};
		size_t len = anbernic_rgb_encode_frame(zones, 2, ANBERNIC_RGB_EFFECT_SOLID, 64, frame);
		expect_size("left-only-len", len, 51);
		for (int i = 0; i < 8; i++) {
			expect_u8("right-off-r", frame[2 + i * 3], 0);
			expect_u8("right-off-g", frame[2 + i * 3 + 1], 0);
			expect_u8("right-off-b", frame[2 + i * 3 + 2], 0);
		}
		for (int i = 8; i < 16; i++) {
			expect_u8("left-on-r", frame[2 + i * 3], 0);
			expect_u8("left-on-g", frame[2 + i * 3 + 1], 255);
			expect_u8("left-on-b", frame[2 + i * 3 + 2], 0);
		}
	}

	/* 7. RG40XX V single zone (0..15) breathing mode (cmd = 3) */
	{
		struct anbernic_rgb_zone_state zone = {
			.start = 0, .count = 16, .brightness = 153, .r = 153, .g = 0, .b = 0,
		};
		size_t len = anbernic_rgb_encode_frame(&zone, 1, ANBERNIC_RGB_EFFECT_BREATHING, 64, frame);
		expect_size("breathing-len", len, 51);
		expect_u8("breathing-cmd", frame[0], 3);
		expect_u8("breathing-bri", frame[1], 153);
		expect_u8("breathing-r0", frame[2], 255);
		expect_u8("breathing-g0", frame[3], 0);
		expect_u8("breathing-b0", frame[4], 0);
		expect_u8("breathing-r15", frame[2 + 15 * 3], 255);
		expect_u8("breathing-csum", frame[50], anbernic_rgb_checksum(frame, 50));
	}

	/* 8. Short 6-byte autonomous modes: cycle (5) and rainbow (6) */
	{
		struct anbernic_rgb_zone_state zones[2] = {
			{ .start = 0, .count = 8, .brightness = 153, .r = 153, .g = 153, .b = 153 },
			{ .start = 8, .count = 8, .brightness = 153, .r = 153, .g = 153, .b = 153 },
		};
		size_t len = anbernic_rgb_encode_frame(zones, 2, ANBERNIC_RGB_EFFECT_CYCLE, 64, frame);
		expect_size("cycle-len", len, 6);
		expect_u8("cycle-cmd", frame[0], 5);
		expect_u8("cycle-bri", frame[1], 153);
		expect_u8("cycle-p2", frame[2], 1);
		expect_u8("cycle-p3", frame[3], 1);
		expect_u8("cycle-speed", frame[4], 64);
		expect_u8("cycle-csum", frame[5], (u8)(5 + 153 + 1 + 1 + 64));

		len = anbernic_rgb_encode_frame(zones, 2, ANBERNIC_RGB_EFFECT_RAINBOW, 96, frame);
		expect_size("rainbow-len", len, 6);
		expect_u8("rainbow-cmd", frame[0], 6);
		expect_u8("rainbow-bri", frame[1], 153);
		expect_u8("rainbow-speed", frame[4], 96);
		expect_u8("rainbow-csum", frame[5], (u8)(6 + 153 + 1 + 1 + 96));
	}

	/* 9. Effect sysfs parsing and reverse naming */
	{
		enum anbernic_rgb_effect eff;
		expect_bool("name-solid", strcmp(anbernic_rgb_effect_name(ANBERNIC_RGB_EFFECT_SOLID), "solid") == 0, true);
		expect_bool("name-breathing", strcmp(anbernic_rgb_effect_name(ANBERNIC_RGB_EFFECT_BREATHING), "breathing") == 0, true);
		expect_bool("name-cycle", strcmp(anbernic_rgb_effect_name(ANBERNIC_RGB_EFFECT_CYCLE), "cycle") == 0, true);
		expect_bool("name-rainbow", strcmp(anbernic_rgb_effect_name(ANBERNIC_RGB_EFFECT_RAINBOW), "rainbow") == 0, true);
		expect_bool("parse-solid", anbernic_rgb_parse_effect("solid\n", &eff), true);
		expect_bool("is-solid", eff == ANBERNIC_RGB_EFFECT_SOLID, true);
		expect_bool("parse-breathing", anbernic_rgb_parse_effect("breathing\r\n", &eff), true);
		expect_bool("is-breathing", eff == ANBERNIC_RGB_EFFECT_BREATHING, true);
		expect_bool("parse-cycle", anbernic_rgb_parse_effect("cycle", &eff), true);
		expect_bool("is-cycle", eff == ANBERNIC_RGB_EFFECT_CYCLE, true);
		expect_bool("parse-rainbow", anbernic_rgb_parse_effect("rainbow ", &eff), true);
		expect_bool("is-rainbow", eff == ANBERNIC_RGB_EFFECT_RAINBOW, true);
		expect_bool("parse-bogus", anbernic_rgb_parse_effect("disco\n", &eff), false);
		expect_bool("parse-empty", anbernic_rgb_parse_effect("\n", &eff), false);
	}

	printf("leds_anbernic_h700_test: all cases passed\n");
	return 0;
}
EOF

cc -std=c99 -Wall -Wextra -Werror -O2 -I "$FIXTURE" "$FIXTURE/test.c" -o "$FIXTURE/test"
"$FIXTURE/test"
