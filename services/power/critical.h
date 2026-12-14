/*
 * Critical-battery graceful poweroff state machine for gizlet-power, kept
 * header-only without Linux headers so critical_test.c runs on any host.
 *
 * The common Linux layer never hardcodes a cell voltage: across all SoCs and
 * battery chemistries/cell counts, it triggers only on dimensionless capacity
 * (<= 1% or kernel capacity_level == "Critical"). An optional board/SoC voltage
 * failsafe can be enabled via GIZLET_POWER_CRITICAL_UV (in microvolts, e.g.
 * from a per-SoC systemd drop-in).
 */
#ifndef GIZLET_POWER_CRITICAL_H
#define GIZLET_POWER_CRITICAL_H

#include <errno.h>
#include <stdlib.h>
#include <string.h>

#define CRITICAL_BATTERY_PERCENT 1
#define CRITICAL_BATTERY_RECOVER_PERCENT 2
#define CRITICAL_BATTERY_HYSTERESIS_UV 80000L
#define CRITICAL_BATTERY_MAX_UV 100000000L
/* Consecutive RESCAN_MS (2 s) polls before triggering poweroff: 16 s. */
#define CRITICAL_BATTERY_SAMPLES 8

struct critical_battery {
    int consecutive;
    /* Optional voltage failsafe in microvolts; 0 disables voltage checks. */
    long critical_uv;
};

/* Parses GIZLET_POWER_CRITICAL_UV in microvolts. Returns 0 (disabled) when
 * unset, empty, non-positive, malformed, or out of range. */
static inline long critical_parse_uv(const char *env) {
    if (!env || !*env) return 0;
    errno = 0;
    char *end = NULL;
    long v = strtol(env, &end, 10);
    if (errno != 0 || end == env || *end != '\0' || v <= 0 || v > CRITICAL_BATTERY_MAX_UV) return 0;
    return v;
}

/* Advances the critical-battery detector by one sample. Returns 1 once the
 * device has stayed in a critical battery state on battery power for
 * CRITICAL_BATTERY_SAMPLES consecutive samples.
 *
 * EXTERNAL: 1 when running on external power.
 * PRESENT:  1 when a system battery is present and readable.
 * PERCENT:  battery capacity 0..100, or -1 if unreadable.
 * LEVEL:    sysfs capacity_level string, or NULL if unreadable.
 * VOLTAGE_UV: battery voltage in microvolts, or -1 if unreadable. */
static inline int critical_battery_update(struct critical_battery *st, int external, int present, int percent,
                                          const char *level, long voltage_uv) {
    if (external || !present) {
        st->consecutive = 0;
        return 0;
    }

    int level_critical = level && strcmp(level, "Critical") == 0;
    int crit_cap = (percent >= 0 && percent <= CRITICAL_BATTERY_PERCENT) || level_critical;
    /* Reject obviously bogus/missing readings (< critical_uv / 2) without
     * assuming a specific cell count. */
    int valid_vol = st->critical_uv > 0 && voltage_uv >= st->critical_uv / 2;
    int crit_vol = valid_vol && voltage_uv <= st->critical_uv;

    if (crit_cap || crit_vol) {
        if (st->consecutive < CRITICAL_BATTERY_SAMPLES) st->consecutive++;
        return st->consecutive >= CRITICAL_BATTERY_SAMPLES;
    }

    int cap_ok = (percent < 0 || percent > CRITICAL_BATTERY_RECOVER_PERCENT) && !level_critical;
    int vol_ok = !valid_vol || voltage_uv > st->critical_uv + CRITICAL_BATTERY_HYSTERESIS_UV;
    if (cap_ok && vol_ok) st->consecutive = 0;
    return 0;
}

#endif
