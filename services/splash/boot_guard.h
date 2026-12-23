/*
 * Early-boot battery guard and offline charging state machine for
 * `gizlet-splash --boot-guard` (gizlet-boot-guard.service).
 *
 * Pure C header without Linux-specific headers so boot_guard_test.c runs on
 * any host computer running Bazel.
 */
#ifndef GIZLET_SPLASH_BOOT_GUARD_H
#define GIZLET_SPLASH_BOOT_GUARD_H

#include <stdbool.h>
#include <stddef.h>
#include <string.h>

#include "../power/battery.h"

/* Early-boot low-battery cutoff on battery power: <= 3%, capacity_level ==
 * "Critical", or board voltage failsafe (GIZLET_BOOT_LOW_UV) confirmed across
 * BG_LOW_CONFIRM_SAMPLES rapid readings. */
#define BG_LOW_BATTERY_PERCENT 3
#define BG_LOW_CONFIRM_SAMPLES 3
#define BG_LOW_SAMPLE_INTERVAL_MS 50

/* UI timing constants (milliseconds). */
#define BG_FADE_MS 300LL
#define BG_LOW_DISPLAY_MS 3500LL
#define BG_SCREEN_TIMEOUT_MS 10000LL
#define BG_HOLD_TO_BOOT_MS 1500LL
#define BG_UNPLUG_DEBOUNCE_MS 1500LL
#define BG_AWAKE_POLL_MS 16
#define BG_BLANK_POLL_MS 500
#define BG_POWER_REFRESH_MS 500LL

/* Backlight brightness targets (% of max_brightness, clamped to [1, saved]). */
#define BG_LOW_BACKLIGHT_PCT 28
#define BG_CHARGE_BACKLIGHT_PCT 50

enum boot_reason {
    BOOT_REASON_UNKNOWN = 0,
    BOOT_REASON_BUTTON,
    BOOT_REASON_CHARGER,
    BOOT_REASON_REBOOT,
};

enum bg_mode {
    BG_MODE_NORMAL = 0,
    BG_MODE_CHARGING,
    BG_MODE_LOW_BATTERY,
};

enum bg_action {
    BG_ACT_CONTINUE = 0,
    BG_ACT_BOOT_NOW,
    BG_ACT_POWER_OFF,
};

static inline const char *boot_reason_name(enum boot_reason r) {
    switch (r) {
    case BOOT_REASON_BUTTON:
        return "button";
    case BOOT_REASON_CHARGER:
        return "charger";
    case BOOT_REASON_REBOOT:
        return "reboot";
    default:
        return "unknown";
    }
}

/* Parses `gizlet.boot_reason=<val>` from a kernel command line string.
 * When repeated, the last occurrence wins (matching Linux kernel behavior). */
static inline enum boot_reason boot_reason_parse_cmdline(const char *cmdline) {
    static const char key[] = "gizlet.boot_reason=";
    const size_t key_len = sizeof(key) - 1;
    enum boot_reason reason = BOOT_REASON_UNKNOWN;
    if (!cmdline) return reason;
    const char *p = cmdline;
    while (*p) {
        while (*p == ' ' || *p == '\t' || *p == '\r' || *p == '\n') p++;
        if (!*p) break;
        const char *start = p;
        while (*p && *p != ' ' && *p != '\t' && *p != '\r' && *p != '\n') p++;
        size_t len = (size_t)(p - start);
        if (len > key_len && memcmp(start, key, key_len) == 0) {
            const char *val = start + key_len;
            size_t vlen = len - key_len;
            if (vlen == 6 && memcmp(val, "button", 6) == 0)
                reason = BOOT_REASON_BUTTON;
            else if (vlen == 7 && memcmp(val, "charger", 7) == 0)
                reason = BOOT_REASON_CHARGER;
            else if (vlen == 6 && memcmp(val, "reboot", 6) == 0)
                reason = BOOT_REASON_REBOOT;
            else
                reason = BOOT_REASON_UNKNOWN;
        }
    }
    return reason;
}

/* Whether PS represents a critically low battery on battery power.
 * Fail-open without a battery or on external power, and ignores bogus
 * uninitialized voltage readings (< boot_low_uv / 2). */
static inline int bg_is_low_battery(const struct power_state *ps, long boot_low_uv) {
    if (!ps || ps->external || !ps->battery_present) return 0;
    if (ps->percent >= 0 && ps->percent <= BG_LOW_BATTERY_PERCENT) return 1;
    if (ps->level[0] && strcmp(ps->level, "Critical") == 0) return 1;
    if (boot_low_uv > 0 && ps->voltage_uv >= boot_low_uv / 2 && ps->voltage_uv <= boot_low_uv) return 1;
    return 0;
}

/* Initial boot-guard decision from the first power-supply sample.
 * Sets *LOW_CONFIRM_NEEDED = 1 when the first sample looks critically low so
 * the caller takes BG_LOW_CONFIRM_SAMPLES - 1 confirming readings before
 * blocking boot. Healthy batteries pay 0 ms confirmation delay. */
static inline enum bg_mode bg_decide_initial(enum boot_reason reason, const struct power_state *ps, long boot_low_uv,
                                             int *low_confirm_needed) {
    if (low_confirm_needed) *low_confirm_needed = 0;
    if (!ps || !ps->battery_present) return BG_MODE_NORMAL;
    if (reason == BOOT_REASON_CHARGER && ps->external) return BG_MODE_CHARGING;
    if (!ps->external && bg_is_low_battery(ps, boot_low_uv)) {
        if (low_confirm_needed) *low_confirm_needed = 1;
        return BG_MODE_LOW_BATTERY;
    }
    return BG_MODE_NORMAL;
}

/* Scales MAX_BRIGHTNESS to PCT (1..100), clamped to [1, limit] where limit is
 * SAVED_BRIGHTNESS when valid so the guard never brightens a dimmer panel. */
static inline int bg_backlight_level(int max_brightness, int saved_brightness, int pct) {
    if (max_brightness <= 0) return 0;
    if (pct <= 0) return 0;
    if (pct > 100) pct = 100;
    int target = (max_brightness * pct + 50) / 100;
    if (target < 1) target = 1;
    int limit = (saved_brightness > 0 && saved_brightness <= max_brightness) ? saved_brightness : max_brightness;
    if (target > limit) target = limit;
    return target;
}

struct bg_state {
    enum bg_mode mode;
    enum boot_reason reason;
    long boot_low_uv;

    long long mode_since_ms;
    long long screen_wake_ms;
    long long hold_since_ms;
    long long unplug_since_ms;
    long long poweroff_fade_ms;

    bool screen_on;
    bool hold_active;
    bool is_full;

    int percent; /* 0..100, or -1 if fuel gauge unreadable */
    int backlight_pct;
    float fade_alpha;    /* 0..1 overall brightness multiplier */
    float hold_progress; /* 0..1 power-key hold progress */
    float anim_sec;      /* elapsed seconds in current mode */
    int poll_timeout_ms;
};

static inline void bg_enter_charging(struct bg_state *st, long long now_ms, const struct power_state *ps) {
    st->mode = BG_MODE_CHARGING;
    st->mode_since_ms = now_ms;
    st->screen_wake_ms = now_ms;
    st->hold_since_ms = -1;
    st->unplug_since_ms = -1;
    st->poweroff_fade_ms = -1;
    st->screen_on = true;
    st->hold_active = false;
    st->hold_progress = 0.0f;
    st->backlight_pct = BG_CHARGE_BACKLIGHT_PCT;
    st->fade_alpha = 0.0f;
    st->anim_sec = 0.0f;
    st->poll_timeout_ms = BG_AWAKE_POLL_MS;
    if (ps) {
        int pct = ps->percent;
        if (pct > 100) pct = 100;
        st->percent = pct;
        st->is_full = ps->full || (ps->external && pct >= 100);
    }
}

static inline void bg_enter_low_battery(struct bg_state *st, long long now_ms, const struct power_state *ps) {
    st->mode = BG_MODE_LOW_BATTERY;
    st->mode_since_ms = now_ms;
    st->screen_wake_ms = now_ms;
    st->hold_since_ms = -1;
    st->unplug_since_ms = -1;
    st->poweroff_fade_ms = -1;
    st->screen_on = true;
    st->hold_active = false;
    st->hold_progress = 0.0f;
    st->backlight_pct = BG_LOW_BACKLIGHT_PCT;
    st->fade_alpha = 0.0f;
    st->anim_sec = 0.0f;
    st->poll_timeout_ms = BG_AWAKE_POLL_MS;
    st->is_full = false;
    if (ps) {
        int pct = ps->percent;
        if (pct > 100) pct = 100;
        st->percent = pct;
    }
}

static inline void bg_init(struct bg_state *st, enum bg_mode mode, enum boot_reason reason, long boot_low_uv,
                           long long now_ms, const struct power_state *ps) {
    memset(st, 0, sizeof(*st));
    st->reason = reason;
    st->boot_low_uv = boot_low_uv;
    st->percent = -1;
    if (mode == BG_MODE_CHARGING) {
        bg_enter_charging(st, now_ms, ps);
    } else if (mode == BG_MODE_LOW_BATTERY) {
        bg_enter_low_battery(st, now_ms, ps);
    } else {
        st->mode = BG_MODE_NORMAL;
    }
}

static inline float bg_clampf(float v, float lo, float hi) { return v < lo ? lo : v > hi ? hi : v; }

/* Advances the state machine to NOW_MS given the latest power-supply snapshot
 * PS and power-key state/edges. Returns BG_ACT_CONTINUE, BG_ACT_BOOT_NOW, or
 * BG_ACT_POWER_OFF. */
static inline enum bg_action bg_step(struct bg_state *st, long long now_ms, const struct power_state *ps,
                                     bool pwr_pressed, bool pwr_released, bool pwr_is_down) {
    if (ps) {
        int pct = ps->percent;
        if (pct > 100) pct = 100;
        st->percent = pct;
        st->is_full = ps->full || (ps->external && pct >= 100);
    }

    if (st->mode == BG_MODE_LOW_BATTERY) {
        /* Plugging in a charger during the warning rescues straight into offline charging. */
        if (ps && ps->external) {
            bg_enter_charging(st, now_ms, ps);
            st->screen_wake_ms = now_ms - BG_FADE_MS;
            st->fade_alpha = 1.0f;
            return BG_ACT_CONTINUE;
        }
        long long elapsed = now_ms - st->mode_since_ms;
        if (elapsed < 0) elapsed = 0;
        st->anim_sec = (float)elapsed / 1000.0f;
        st->screen_on = true;
        st->backlight_pct = BG_LOW_BACKLIGHT_PCT;
        st->poll_timeout_ms = BG_AWAKE_POLL_MS;
        if (elapsed >= BG_LOW_DISPLAY_MS + BG_FADE_MS) {
            st->fade_alpha = 0.0f;
            st->screen_on = false;
            return BG_ACT_POWER_OFF;
        }
        if (elapsed >= BG_LOW_DISPLAY_MS) {
            st->fade_alpha = bg_clampf(1.0f - (float)(elapsed - BG_LOW_DISPLAY_MS) / (float)BG_FADE_MS, 0.0f, 1.0f);
        } else if (elapsed < BG_FADE_MS) {
            st->fade_alpha = bg_clampf((float)elapsed / (float)BG_FADE_MS, 0.0f, 1.0f);
        } else {
            st->fade_alpha = 1.0f;
        }
        return BG_ACT_CONTINUE;
    }

    if (st->mode != BG_MODE_CHARGING) return BG_ACT_BOOT_NOW;

    st->backlight_pct = BG_CHARGE_BACKLIGHT_PCT;
    long long elapsed = now_ms - st->mode_since_ms;
    if (elapsed < 0) elapsed = 0;
    st->anim_sec = (float)elapsed / 1000.0f;

    /* External power removal debounce -> clean poweroff. */
    if (ps && !ps->external) {
        if (st->unplug_since_ms < 0) st->unplug_since_ms = now_ms;
        if (now_ms - st->unplug_since_ms >= BG_UNPLUG_DEBOUNCE_MS) {
            if (!st->screen_on) return BG_ACT_POWER_OFF;
            if (st->poweroff_fade_ms < 0) st->poweroff_fade_ms = now_ms;
            long long f = now_ms - st->poweroff_fade_ms;
            if (f >= BG_FADE_MS) {
                st->fade_alpha = 0.0f;
                st->screen_on = false;
                return BG_ACT_POWER_OFF;
            }
            st->fade_alpha = bg_clampf(1.0f - (float)f / (float)BG_FADE_MS, 0.0f, 1.0f);
            st->poll_timeout_ms = BG_AWAKE_POLL_MS;
            return BG_ACT_CONTINUE;
        }
    } else if (ps && ps->external) {
        st->unplug_since_ms = -1;
        st->poweroff_fade_ms = -1;
    }

    /* Power key handling: short press wakes screen, 1.5 s continuous hold boots OS. */
    if (pwr_pressed) {
        if (!st->screen_on) {
            st->screen_on = true;
            st->screen_wake_ms = now_ms;
        } else {
            /* Keep full brightness if already awake (avoid restarting fade-in). */
            if (now_ms - st->screen_wake_ms >= BG_FADE_MS) st->screen_wake_ms = now_ms - BG_FADE_MS;
        }
        st->hold_active = true;
        st->hold_since_ms = now_ms;
        st->hold_progress = 0.0f;
    }
    if (pwr_released) {
        st->hold_active = false;
        st->hold_since_ms = -1;
        st->hold_progress = 0.0f;
        if (st->screen_on && now_ms - st->screen_wake_ms >= BG_FADE_MS) {
            st->screen_wake_ms = now_ms - BG_FADE_MS;
        }
    }
    if (st->hold_active) {
        if (!pwr_is_down) {
            st->hold_active = false;
            st->hold_since_ms = -1;
            st->hold_progress = 0.0f;
        } else {
            long long held = now_ms - st->hold_since_ms;
            if (held < 0) held = 0;
            st->hold_progress = bg_clampf((float)held / (float)BG_HOLD_TO_BOOT_MS, 0.0f, 1.0f);
            if (now_ms - st->screen_wake_ms >= BG_FADE_MS) st->screen_wake_ms = now_ms - BG_FADE_MS;
            if (held >= BG_HOLD_TO_BOOT_MS) {
                /* Never boot onto an unplugged critically low battery. */
                if (ps && !ps->external && bg_is_low_battery(ps, st->boot_low_uv)) {
                    bg_enter_low_battery(st, now_ms, ps);
                    st->fade_alpha = 1.0f;
                    return BG_ACT_CONTINUE;
                }
                return BG_ACT_BOOT_NOW;
            }
        }
    }

    /* Screen auto-blank timeout while idle in offline charging mode. */
    if (st->screen_on) {
        long long awake = now_ms - st->screen_wake_ms;
        if (awake < 0) awake = 0;
        if (!st->hold_active && awake >= BG_SCREEN_TIMEOUT_MS + BG_FADE_MS) {
            st->screen_on = false;
            st->fade_alpha = 0.0f;
            st->poll_timeout_ms = BG_BLANK_POLL_MS;
        } else if (!st->hold_active && awake >= BG_SCREEN_TIMEOUT_MS) {
            st->fade_alpha = bg_clampf(1.0f - (float)(awake - BG_SCREEN_TIMEOUT_MS) / (float)BG_FADE_MS, 0.0f, 1.0f);
            st->poll_timeout_ms = BG_AWAKE_POLL_MS;
        } else if (awake < BG_FADE_MS) {
            st->fade_alpha = bg_clampf((float)awake / (float)BG_FADE_MS, 0.0f, 1.0f);
            st->poll_timeout_ms = BG_AWAKE_POLL_MS;
        } else {
            st->fade_alpha = 1.0f;
            st->poll_timeout_ms = BG_AWAKE_POLL_MS;
        }
    } else {
        st->fade_alpha = 0.0f;
        st->poll_timeout_ms = BG_BLANK_POLL_MS;
    }

    return BG_ACT_CONTINUE;
}

#endif
