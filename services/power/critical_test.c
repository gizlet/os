/* Critical-battery graceful shutdown state machine tests (critical.h). */
#include "critical.h"

#include <stdio.h>

static int failures;

static void check(int ok, const char *what) {
    if (!ok) {
        fprintf(stderr, "FAIL: %s\n", what);
        failures++;
    }
}

int main(void) {
    check(critical_parse_uv(NULL) == 0, "null env disables voltage failsafe");
    check(critical_parse_uv("") == 0, "empty env disables voltage failsafe");
    check(critical_parse_uv("0") == 0, "zero disables voltage failsafe");
    check(critical_parse_uv("-3260000") == 0, "negative value rejected");
    check(critical_parse_uv("3260000uV") == 0, "trailing suffix rejected");
    check(critical_parse_uv("abc") == 0, "non-numeric rejected");
    check(critical_parse_uv("999999999999999999999") == 0, "overflow rejected");
    check(critical_parse_uv("3260000") == 3260000L, "valid RK3326 threshold parsed");

    /* Without GIZLET_POWER_CRITICAL_UV, low voltage alone never triggers. */
    struct critical_battery st = {.critical_uv = 0};
    for (int i = 0; i < CRITICAL_BATTERY_SAMPLES + 2; i++) {
        check(!critical_battery_update(&st, 0, 1, 50, "Normal", 3100000), "no voltage shutdown when unconfigured");
    }
    check(st.consecutive == 0, "counter stays 0 when unconfigured");

    /* Dimensionless capacity <= 1% triggers on the 8th consecutive sample. */
    for (int i = 1; i < CRITICAL_BATTERY_SAMPLES; i++) {
        check(!critical_battery_update(&st, 0, 1, 1, "Low", 3400000), "not triggered before 8 samples");
    }
    check(critical_battery_update(&st, 0, 1, 1, "Low", 3400000), "triggers at 8th sample at 1%");

    /* Plugging in external power clears immediately. */
    check(!critical_battery_update(&st, 1, 1, 0, "Critical", 3100000), "external power cancels");
    check(st.consecutive == 0, "external power resets counter");

    /* Kernel capacity_level == Critical triggers even if percent is unreadable. */
    for (int i = 1; i < CRITICAL_BATTERY_SAMPLES; i++) {
        check(!critical_battery_update(&st, 0, 1, -1, "Critical", -1), "Critical level counts up");
    }
    check(critical_battery_update(&st, 0, 1, -1, "Critical", -1), "Critical level triggers at 8th sample");

    /* Hysteresis: dipping to 1%, bouncing to 2% holds count, recovering to 3% resets. */
    st = (struct critical_battery){.critical_uv = 0};
    for (int i = 0; i < 4; i++) critical_battery_update(&st, 0, 1, 1, "Low", 3400000);
    check(st.consecutive == 4, "4 samples at 1%");
    check(!critical_battery_update(&st, 0, 1, 2, "Low", 3400000), "2% stays in hysteresis band");
    check(st.consecutive == 4, "2% preserves count");
    check(!critical_battery_update(&st, 0, 1, 3, "Low", 3400000), "3% exits hysteresis band");
    check(st.consecutive == 0, "3% resets counter");

    /* Sitting forever at 2% never triggers. */
    for (int i = 0; i < CRITICAL_BATTERY_SAMPLES + 4; i++) {
        check(!critical_battery_update(&st, 0, 1, 2, "Low", 3400000), "steady 2% never triggers");
    }
    check(st.consecutive == 0, "steady 2% keeps count at 0");

    /* Per-SoC voltage failsafe enabled (RK3326 3.26 V). */
    st = (struct critical_battery){.critical_uv = 3260000L};
    /* Bogus/missing voltage (< critical_uv / 2) is ignored. */
    for (int i = 0; i < CRITICAL_BATTERY_SAMPLES + 2; i++) {
        check(!critical_battery_update(&st, 0, 1, 20, "Normal", 0), "0 uV ignored");
        check(!critical_battery_update(&st, 0, 1, 20, "Normal", -1), "-1 uV ignored");
        check(!critical_battery_update(&st, 0, 1, 20, "Normal", 1000000), "1.0 V bogus ignored");
    }
    /* Missing battery never triggers. */
    check(!critical_battery_update(&st, 0, 0, 0, "Critical", 3200000), "no battery never triggers");

    /* Sustained <= 3.26 V triggers even if capacity still reports 20%. */
    for (int i = 1; i < CRITICAL_BATTERY_SAMPLES; i++) {
        check(!critical_battery_update(&st, 0, 1, 20, "Normal", 3250000), "voltage failsafe debounces");
    }
    /* Brief recovery inside hysteresis band (3.30 V <= 3.34 V) preserves count; > 3.34 V resets. */
    check(!critical_battery_update(&st, 0, 1, 20, "Normal", 3300000), "3.30 V stays in hysteresis");
    check(st.consecutive == CRITICAL_BATTERY_SAMPLES - 1, "hysteresis keeps voltage count");
    check(critical_battery_update(&st, 0, 1, 20, "Normal", 3260000), "8th low-voltage sample triggers");
    check(!critical_battery_update(&st, 0, 1, 20, "Normal", 3350000), "3.35 V recovers above hysteresis");
    check(st.consecutive == 0, "3.35 V resets counter");

    if (failures) return 1;
    puts("critical_test: ok");
    return 0;
}
