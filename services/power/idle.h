/*
 * Whether controls held still count as use. A held button or a stick kept
 * pushed sends no further events, so gizlet-power also looks at what is held
 * now before it dims the screen or puts the device to sleep. Plain C, without
 * Linux headers, so idle_test.c runs on any computer.
 */
#ifndef GIZLET_POWER_IDLE_H
#define GIZLET_POWER_IDLE_H

#include <stddef.h>
#include <stdlib.h>
#include <string.h>

/* Whether a power supply, from its sysfs TYPE, SCOPE, STATUS and ONLINE (NULL
 * or -1 when absent), says the device runs on external power: a mains or USB
 * supply online, or a battery charging, full or "Not charging" when the
 * board opts in to that interpretation. Supplies of scope Device belong to
 * peripherals, such as a gamepad charging from the OTG port. */
static inline int idle_supply_external(const char *type, const char *scope, const char *status, int online, int not_charging_is_external) {
    if (!type || (scope && strcmp(scope, "Device") == 0)) return 0;
    if (strcmp(type, "Battery") == 0) {
        return status && (strcmp(status, "Charging") == 0 || strcmp(status, "Full") == 0 ||
                          (not_charging_is_external && strcmp(status, "Not charging") == 0));
    }
    return online == 1;
}

/* External-power change must hold steady for 4 s (two 2 s scans after first
 * sight) before flipping sleep timers or waking the screen, filtering momentary
 * cable or USB enumeration glitches. */
#define EXTERNAL_DEBOUNCE_MS 4000LL

struct external_debounce {
    int stable;
    int pending;
    int active;
    long long pending_since;
};

/* Updates D with the raw external-power reading at NOW_MS; returns 1 when
 * D->stable changes. */
static inline int idle_debounce_external(struct external_debounce *d, int raw, long long now_ms) {
    if (raw == d->stable) {
        d->pending = raw;
        d->active = 0;
        return 0;
    }
    if (!d->active || raw != d->pending) {
        d->pending = raw;
        d->pending_since = now_ms;
        d->active = 1;
        return 0;
    }
    if (now_ms - d->pending_since < EXTERNAL_DEBOUNCE_MS) return 0;
    d->stable = raw;
    d->active = 0;
    return 1;
}

/* Whether any bit of a key-state bitmap (EVIOCGKEY) is set. */
static inline int idle_any_key(const unsigned char *keys, size_t bytes) {
    for (size_t i = 0; i < bytes; i++) {
        if (keys[i]) return 1;
    }
    return 0;
}

/* Whether an EV_ABS axis should be tracked as a holdable control (stick,
 * trigger, or hat). Direct touchscreens (INPUT_PROP_DIRECT) report pointer
 * coordinates rather than centered axes and track finger contact via
 * BTN_TOUCH; multitouch protocol axes (ABS_MT_*) are likewise never centered
 * sticks. */
static inline int idle_axis_trackable(int direct, int multitouch) {
    return !direct && !multitouch;
}

/* Whether an axis is in use now. A hat is in use off center; a stick or a
 * trigger when it is more than an eighth of its range from where it rests,
 * its value when the device was opened, so sensor noise and drift do not
 * count. */
static inline int idle_axis_engaged(int value, int rest, int min, int max, int hat) {
    if (hat) return value != 0;
    int range = max - min;
    return range > 0 && abs(value - rest) * 8 >= range;
}

/* Where an axis rests, from its range rather than from its value when the
 * device was opened, which may be a stick held at that moment. Sticks rest
 * in the middle. A trigger (TRIGGER: ABS_Z, ABS_RZ, ABS_GAS, ABS_BRAKE) rests
 * at its minimum when it reads near it; some pads report a second stick on
 * ABS_Z and ABS_RZ, which then rests in the middle. */
static inline int idle_axis_rest(int trigger, int value, int min, int max) {
    int range = max - min;
    if (trigger && range > 0 && (value - min) * 8 <= range) return min;
    return min + range / 2;
}

/* How long controls held without any new input keep the device awake: long
 * enough for any held button in a game, short enough that an axis whose rest
 * was guessed wrong cannot keep it on for good. */
#define IDLE_HELD_LIMIT_MS (10 * 60 * 1000LL)

/* Whether what is held still counts, LAST_EVENT ms being the last real input. */
static inline int idle_held_counts(long long now, long long last_event) {
    return now - last_event < IDLE_HELD_LIMIT_MS;
}

/* What to replay to every reader of an axis when the inputs are released:
 * SEEN is its value when they were grabbed, NOW its value now. While grabbed,
 * the kernel kept the axis at NOW and told no other reader, and it drops an
 * event that repeats the value it holds; so a change is replayed as SEEN, then
 * NOW. Returns how many values it put in OUT. */
static inline int idle_resync(int seen, int now, int out[2]) {
    if (seen == now) return 0;
    out[0] = seen;
    out[1] = now;
    return 2;
}

/* SCREEN_OFF is time to sleep; the screen stays off when sleep fails. */
enum screen_state { SCREEN_ON, SCREEN_DIM, SCREEN_OFF };

/* The screen's state at NOW (ms), from the one it is in. SECONDS is the
 * sleep timeout, 0 for never; it dims DIM_SECONDS before, when the timeout is
 * long enough. HELD says a control is held now: that is use, so the device
 * never sleeps, and the inputs are never grabbed, while a button is down that
 * an app has seen pressed and must see released. *LAST_USE is moved to NOW
 * then. Waking from off is left to presses. */
static inline enum screen_state idle_next(enum screen_state s, long long now, long long *last_use, int seconds,
                                          int dim_seconds, int held) {
    if (seconds == 0) return SCREEN_ON;
    if (s == SCREEN_OFF) return SCREEN_OFF;
    if (held) {
        *last_use = now;
        return SCREEN_ON;
    }
    long long off_at = *last_use + (long long)seconds * 1000;
    long long dim_at = off_at - (seconds > dim_seconds * 2 ? (long long)dim_seconds * 1000 : 0);
    if (now >= off_at) return SCREEN_OFF;
    if (now >= dim_at) return SCREEN_DIM;
    return s;
}

#endif
