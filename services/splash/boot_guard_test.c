/*
 * Host unit tests for the early-boot battery guard and offline charging state
 * machine (boot_guard.h).
 */
#define _GNU_SOURCE
#include <math.h>
#include <stdio.h>
#include <string.h>

#include "../power/critical.h"
#include "boot_guard.h"

static int failures;

#define CHECK(cond)                                                                                                    \
    do {                                                                                                               \
        if (!(cond)) {                                                                                                 \
            fprintf(stderr, "%s:%d: %s\n", __FILE__, __LINE__, #cond);                                                 \
            failures++;                                                                                                \
        }                                                                                                              \
    } while (0)

static struct power_state make_ps(int external, int present, int percent, long uv, const char *level, int full) {
    struct power_state ps = {
        .external = external,
        .battery_present = present,
        .charging = external && !full,
        .full = full,
        .percent = percent,
        .voltage_uv = uv,
    };
    if (level) snprintf(ps.level, sizeof ps.level, "%s", level);
    return ps;
}

static void test_cmdline_parsing(void) {
    CHECK(boot_reason_parse_cmdline(NULL) == BOOT_REASON_UNKNOWN);
    CHECK(boot_reason_parse_cmdline("") == BOOT_REASON_UNKNOWN);
    CHECK(boot_reason_parse_cmdline("console=ttyS0 root=PARTUUID=1234-02 ro") == BOOT_REASON_UNKNOWN);
    CHECK(boot_reason_parse_cmdline("gizlet.boot_reason=charger") == BOOT_REASON_CHARGER);
    CHECK(boot_reason_parse_cmdline("console=ttyS0 gizlet.boot_reason=button ro") == BOOT_REASON_BUTTON);
    CHECK(boot_reason_parse_cmdline("  gizlet.boot_reason=reboot\n") == BOOT_REASON_REBOOT);
    CHECK(boot_reason_parse_cmdline("gizlet.boot_reason=unknown") == BOOT_REASON_UNKNOWN);
    CHECK(boot_reason_parse_cmdline("gizlet.boot_reason=bogus") == BOOT_REASON_UNKNOWN);
    /* Substring key must not match. */
    CHECK(boot_reason_parse_cmdline("foo_gizlet.boot_reason=charger") == BOOT_REASON_UNKNOWN);
    /* Repeated parameter: last value wins. */
    CHECK(boot_reason_parse_cmdline("gizlet.boot_reason=charger gizlet.boot_reason=reboot") == BOOT_REASON_REBOOT);
    CHECK(boot_reason_parse_cmdline("gizlet.boot_reason=button\tgizlet.boot_reason=charger") == BOOT_REASON_CHARGER);
}

static void test_low_battery_and_initial_decision(void) {
    const long uv_thr = 3450000L;
    int confirm = 0;

    /* No battery (QEMU): always fail-open into normal boot. */
    struct power_state no_bat = make_ps(0, 0, -1, -1, NULL, 0);
    CHECK(bg_is_low_battery(&no_bat, uv_thr) == 0);
    CHECK(bg_decide_initial(BOOT_REASON_CHARGER, &no_bat, uv_thr, &confirm) == BG_MODE_NORMAL && confirm == 0);

    /* Charger wake with USB connected -> offline charging regardless of capacity. */
    struct power_state chg_dead = make_ps(1, 1, 0, 3200000, "Critical", 0);
    CHECK(bg_is_low_battery(&chg_dead, uv_thr) == 0);
    CHECK(bg_decide_initial(BOOT_REASON_CHARGER, &chg_dead, uv_thr, &confirm) == BG_MODE_CHARGING && confirm == 0);

    /* Warm reboot while plugged in -> normal boot (never trapped in offline charging). */
    CHECK(bg_decide_initial(BOOT_REASON_REBOOT, &chg_dead, uv_thr, &confirm) == BG_MODE_NORMAL && confirm == 0);

    /* Power button while plugged in -> normal boot even at 0% (external power covers spike). */
    CHECK(bg_decide_initial(BOOT_REASON_BUTTON, &chg_dead, uv_thr, &confirm) == BG_MODE_NORMAL && confirm == 0);

    /* Unplugged low capacity (<= 3%) -> low-battery warning with confirmation required. */
    struct power_state low_cap = make_ps(0, 1, 3, 3600000, "Normal", 0);
    CHECK(bg_is_low_battery(&low_cap, uv_thr) == 1);
    CHECK(bg_decide_initial(BOOT_REASON_BUTTON, &low_cap, uv_thr, &confirm) == BG_MODE_LOW_BATTERY && confirm == 1);

    /* Unplugged 4% and healthy voltage -> immediate normal boot (0 ms wait). */
    struct power_state ok_cap = make_ps(0, 1, 4, 3600000, "Normal", 0);
    CHECK(bg_is_low_battery(&ok_cap, uv_thr) == 0);
    CHECK(bg_decide_initial(BOOT_REASON_BUTTON, &ok_cap, uv_thr, &confirm) == BG_MODE_NORMAL && confirm == 0);

    /* Unplugged kernel Critical level overrides percentage. */
    struct power_state crit_lvl = make_ps(0, 1, 12, 3700000, "Critical", 0);
    CHECK(bg_is_low_battery(&crit_lvl, uv_thr) == 1);

    /* Unplugged low voltage (<= 3.45 V) catches uncalibrated fuel gauge. */
    struct power_state low_uv = make_ps(0, 1, -1, 3440000, NULL, 0);
    CHECK(bg_is_low_battery(&low_uv, uv_thr) == 1);
    CHECK(bg_is_low_battery(&low_uv, 0) == 0); /* voltage failsafe disabled when 0 */

    /* Bogus zero/near-zero voltage (< threshold/2) is rejected. */
    struct power_state bogus_uv = make_ps(0, 1, 50, 0, NULL, 0);
    CHECK(bg_is_low_battery(&bogus_uv, uv_thr) == 0);
    struct power_state bogus_uv2 = make_ps(0, 1, -1, 1000000, NULL, 0);
    CHECK(bg_is_low_battery(&bogus_uv2, uv_thr) == 0);

    /* Charger wake reason but cable already unplugged: normal if healthy, low if dead. */
    CHECK(bg_decide_initial(BOOT_REASON_CHARGER, &ok_cap, uv_thr, &confirm) == BG_MODE_NORMAL);
    CHECK(bg_decide_initial(BOOT_REASON_CHARGER, &low_cap, uv_thr, &confirm) == BG_MODE_LOW_BATTERY && confirm == 1);
}

static void test_backlight_scaling(void) {
    CHECK(bg_backlight_level(255, 200, 28) == 71);
    CHECK(bg_backlight_level(255, 200, 50) == 128);
    /* Discrete 11-step pwm-backlight (TRIMUI Brick Pro). */
    CHECK(bg_backlight_level(11, 8, 28) == 3);
    CHECK(bg_backlight_level(11, 8, 50) == 6);
    /* Never brightens above saved brightness. */
    CHECK(bg_backlight_level(255, 40, 50) == 40);
    CHECK(bg_backlight_level(10, 0, 28) == 3);
    CHECK(bg_backlight_level(1, 1, 28) == 1);
    CHECK(bg_backlight_level(0, 0, 50) == 0);
}

static void test_low_battery_poweroff_and_rescue(void) {
    struct power_state low = make_ps(0, 1, 1, 3320000, "Critical", 0);
    struct bg_state st;
    bg_init(&st, BG_MODE_LOW_BATTERY, BOOT_REASON_BUTTON, 3450000L, 1000, &low);

    CHECK(bg_step(&st, 1000, &low, false, false, false) == BG_ACT_CONTINUE);
    CHECK(st.screen_on && st.backlight_pct == BG_LOW_BACKLIGHT_PCT);
    CHECK(fabsf(st.fade_alpha - 0.0f) < 0.01f);

    CHECK(bg_step(&st, 1300, &low, false, false, false) == BG_ACT_CONTINUE);
    CHECK(fabsf(st.fade_alpha - 1.0f) < 0.01f);

    CHECK(bg_step(&st, 1000 + BG_LOW_DISPLAY_MS + 150, &low, false, false, false) == BG_ACT_CONTINUE);
    CHECK(st.fade_alpha > 0.4f && st.fade_alpha < 0.6f);

    CHECK(bg_step(&st, 1000 + BG_LOW_DISPLAY_MS + BG_FADE_MS, &low, false, false, false) == BG_ACT_POWER_OFF);

    /* Plug-in rescue during warning switches cleanly to offline charging without fading down. */
    bg_init(&st, BG_MODE_LOW_BATTERY, BOOT_REASON_BUTTON, 3450000L, 2000, &low);
    CHECK(bg_step(&st, 3200, &low, false, false, false) == BG_ACT_CONTINUE);
    struct power_state plugged = make_ps(1, 1, 1, 3550000, NULL, 0);
    CHECK(bg_step(&st, 3250, &plugged, false, false, false) == BG_ACT_CONTINUE);
    CHECK(st.mode == BG_MODE_CHARGING && st.screen_on && st.backlight_pct == BG_CHARGE_BACKLIGHT_PCT);
    CHECK(fabsf(st.fade_alpha - 1.0f) < 0.01f);
    /* Next tick remains at full alpha (no dip back to fade-in). */
    CHECK(bg_step(&st, 3266, &plugged, false, false, false) == BG_ACT_CONTINUE);
    CHECK(fabsf(st.fade_alpha - 1.0f) < 0.01f);
}

static void test_offline_charging_flows(void) {
    struct power_state chg = make_ps(1, 1, 45, 3920000, NULL, 0);
    struct bg_state st;
    long long t = 10000;
    bg_init(&st, BG_MODE_CHARGING, BOOT_REASON_CHARGER, 3450000L, t, &chg);

    /* Fade in and stay awake until screen timeout. */
    CHECK(bg_step(&st, t + 300, &chg, false, false, false) == BG_ACT_CONTINUE);
    CHECK(st.screen_on && fabsf(st.fade_alpha - 1.0f) < 0.01f && st.poll_timeout_ms == BG_AWAKE_POLL_MS);

    /* Auto-blank after BG_SCREEN_TIMEOUT_MS + BG_FADE_MS. */
    t += BG_SCREEN_TIMEOUT_MS + BG_FADE_MS;
    CHECK(bg_step(&st, t, &chg, false, false, false) == BG_ACT_CONTINUE);
    CHECK(!st.screen_on && st.fade_alpha == 0.0f && st.poll_timeout_ms == BG_BLANK_POLL_MS);

    /* Short tap while blanked wakes screen for another 10 s without booting. */
    t += 5000;
    CHECK(bg_step(&st, t, &chg, true, false, true) == BG_ACT_CONTINUE);
    CHECK(st.screen_on && st.hold_active);
    CHECK(bg_step(&st, t + 200, &chg, false, true, false) == BG_ACT_CONTINUE);
    CHECK(st.screen_on && !st.hold_active && st.hold_progress == 0.0f);
    CHECK(bg_step(&st, t + 5000, &chg, false, false, false) == BG_ACT_CONTINUE);
    CHECK(st.screen_on);

    /* Single-frame press+release tap wakes blanked screen without getting stuck. */
    t += BG_SCREEN_TIMEOUT_MS + BG_FADE_MS + 100;
    CHECK(bg_step(&st, t, &chg, false, false, false) == BG_ACT_CONTINUE);
    CHECK(!st.screen_on);
    t += 1000;
    CHECK(bg_step(&st, t, &chg, true, true, false) == BG_ACT_CONTINUE);
    CHECK(st.screen_on && !st.hold_active);

    /* Momentary unplug (< 1.5 s) then re-plug does not power off. */
    struct power_state unp = make_ps(0, 1, 45, 3850000, NULL, 0);
    CHECK(bg_step(&st, t + 100, &unp, false, false, false) == BG_ACT_CONTINUE);
    CHECK(bg_step(&st, t + 1000, &unp, false, false, false) == BG_ACT_CONTINUE);
    CHECK(bg_step(&st, t + 1100, &chg, false, false, false) == BG_ACT_CONTINUE);
    CHECK(st.unplug_since_ms == -1);

    /* Holding power for 1.5 s boots cleanly. */
    t += 2000;
    CHECK(bg_step(&st, t, &chg, true, false, true) == BG_ACT_CONTINUE);
    CHECK(bg_step(&st, t + 750, &chg, false, false, true) == BG_ACT_CONTINUE);
    CHECK(st.hold_progress > 0.45f && st.hold_progress < 0.55f);
    CHECK(bg_step(&st, t + BG_HOLD_TO_BOOT_MS, &chg, false, false, true) == BG_ACT_BOOT_NOW);

    /* Unplugging while awake fades out then powers off after debounce. */
    bg_init(&st, BG_MODE_CHARGING, BOOT_REASON_CHARGER, 3450000L, 50000, &chg);
    CHECK(bg_step(&st, 50500, &chg, false, false, false) == BG_ACT_CONTINUE);
    CHECK(bg_step(&st, 51000, &unp, false, false, false) == BG_ACT_CONTINUE);
    CHECK(bg_step(&st, 51000 + BG_UNPLUG_DEBOUNCE_MS, &unp, false, false, false) == BG_ACT_CONTINUE);
    CHECK(bg_step(&st, 51000 + BG_UNPLUG_DEBOUNCE_MS + BG_FADE_MS, &unp, false, false, false) == BG_ACT_POWER_OFF);

    /* Unplugging while screen blanked powers off immediately after debounce. */
    bg_init(&st, BG_MODE_CHARGING, BOOT_REASON_CHARGER, 3450000L, 70000, &chg);
    CHECK(bg_step(&st, 70000 + BG_SCREEN_TIMEOUT_MS + BG_FADE_MS, &chg, false, false, false) == BG_ACT_CONTINUE);
    CHECK(!st.screen_on);
    CHECK(bg_step(&st, 90000, &unp, false, false, false) == BG_ACT_CONTINUE);
    CHECK(bg_step(&st, 90000 + BG_UNPLUG_DEBOUNCE_MS, &unp, false, false, false) == BG_ACT_POWER_OFF);

    /* Holding power while unplugged on a dead battery must NOT boot into full OS. */
    struct power_state dead_unp = make_ps(0, 1, 1, 3300000, "Critical", 0);
    bg_init(&st, BG_MODE_CHARGING, BOOT_REASON_CHARGER, 3450000L, 100000, &chg);
    CHECK(bg_step(&st, 100500, &chg, true, false, true) == BG_ACT_CONTINUE);
    /* Unplugged right before hold finishes: drops into low-battery warning instead of booting! */
    CHECK(bg_step(&st, 100500 + BG_HOLD_TO_BOOT_MS, &dead_unp, false, false, true) == BG_ACT_CONTINUE);
    CHECK(st.mode == BG_MODE_LOW_BATTERY);

    /* Full battery detection (both status=Full and RK817 external + 100%). */
    struct power_state rk_full = make_ps(1, 1, 100, 4190000, NULL, 0);
    bg_init(&st, BG_MODE_CHARGING, BOOT_REASON_CHARGER, 3450000L, 200000, &rk_full);
    CHECK(st.is_full && st.percent == 100);
}

int main(void) {
    test_cmdline_parsing();
    test_low_battery_and_initial_decision();
    test_backlight_scaling();
    test_low_battery_poweroff_and_rescue();
    test_offline_charging_flows();
    if (failures) {
        fprintf(stderr, "%d checks failed\n", failures);
        return 1;
    }
    puts("boot_guard: all checks passed");
    return 0;
}
