/*
 * What apps ask of gizlet-power through its socket, kept apart so it can be
 * tested without a device.
 *
 * Each connection holds one lease, set by the lines it sends:
 *
 *   inhibit-sleep Allow dimming and screen-off on idle to save backlight power,
 *                 but keep the CPU and network awake instead of entering deep
 *                 sleep until released (plus a short grace period). The power
 *                 key and explicit Sleep still suspend immediately. Used for
 *                 systemd-logind `sleep` inhibitors (such as active SSH).
 *   awake         No dimming and no idle sleep, with the screen on. The power
 *                 key still sleeps the device. For video, read-along audio, and
 *                 systemd-logind `idle` inhibitors.
 *   screen off    No sleep, with the backlight off and the inputs left to the
 *                 app. The power key does not sleep the device; the app gets a
 *                 "power" line instead. For listening with the screen locked.
 *   screen on     The backlight on again, still without sleep, and the power
 *                 key still the app's, as when a locked screen lights up.
 *   release       Back to the idle timer, as when the connection closes.
 *   sleep         Sleep now, as the launcher's Sleep does.
 *   playing       Something plays in the background (the system UI service
 *                 holds this for the current media session). Besides the lease
 *                 above, nothing sleeps the device: idle, the power key and
 *                 Sleep turn the screen off instead, and a button press or the
 *                 power key lights it again. Volume keys keep working with the
 *                 screen off. Ignored while the battery is nearly empty.
 *   not playing   The flag set by `playing` is cleared; `release` clears it too.
 *
 * gizlet-power sends "power" while a lease takes the power key, and
 * "battery-low" when the battery is nearly empty, after which it drops every
 * lease so the device sleeps as usual.
 */
#ifndef GIZLET_POWER_LEASE_H
#define GIZLET_POWER_LEASE_H

#include <string.h>

/* In order of how much they hold the device: combining takes the most. */
enum lease { LEASE_NONE, LEASE_INHIBIT_SLEEP, LEASE_AWAKE, LEASE_LIT, LEASE_DARK };

enum request {
    REQUEST_UNKNOWN,
    REQUEST_INHIBIT_SLEEP,
    REQUEST_AWAKE,
    REQUEST_SCREEN_OFF,
    REQUEST_SCREEN_ON,
    REQUEST_RELEASE,
    REQUEST_SLEEP,
    REQUEST_PLAYING,
    REQUEST_NOT_PLAYING,
    REQUEST_WATCH_SCREEN,
};

/* Battery percentage at or below which the leases end. */
#define LEASE_BATTERY_LOW 3

/* Reads one line, without its line ending and surrounding blanks. */
static inline enum request lease_parse(const char *line) {
    while (*line == ' ' || *line == '\t') line++;
    size_t n = strlen(line);
    while (n > 0 && (line[n - 1] == '\n' || line[n - 1] == '\r' || line[n - 1] == ' ' || line[n - 1] == '\t')) n--;
    static const struct {
        const char *word;
        enum request request;
    } words[] = {
        {"inhibit-sleep", REQUEST_INHIBIT_SLEEP},
        {"awake", REQUEST_AWAKE},     {"screen off", REQUEST_SCREEN_OFF}, {"screen on", REQUEST_SCREEN_ON},
        {"release", REQUEST_RELEASE}, {"sleep", REQUEST_SLEEP},
        {"playing", REQUEST_PLAYING}, {"not playing", REQUEST_NOT_PLAYING},
        {"watch-screen", REQUEST_WATCH_SCREEN},
    };
    for (size_t i = 0; i < sizeof words / sizeof words[0]; i++) {
        if (strlen(words[i].word) == n && strncmp(line, words[i].word, n) == 0) return words[i].request;
    }
    return REQUEST_UNKNOWN;
}

/* Whether a client may send REQUEST: only root (UID 0) may trigger immediate
 * system sleep, while apps may hold awake/screen/playing leases. */
static inline int lease_request_allowed(enum request request, int is_root) {
    if (request == REQUEST_SLEEP) return is_root != 0;
    return 1;
}

/* The lease after REQUEST; sleep and unknown lines leave it as it was. */
static inline enum lease lease_apply(enum lease current, enum request request) {
    switch (request) {
    case REQUEST_INHIBIT_SLEEP:
        return LEASE_INHIBIT_SLEEP;
    case REQUEST_AWAKE:
        return LEASE_AWAKE;
    case REQUEST_SCREEN_OFF:
        return LEASE_DARK;
    case REQUEST_SCREEN_ON:
        return LEASE_LIT;
    case REQUEST_RELEASE:
        return LEASE_NONE;
    default:
        return current;
    }
}

/* Whether the connection plays after REQUEST: playing and its lease are apart,
 * so `playing` leaves the lease, and the lease words leave `playing`. */
static inline int lease_playing_apply(int playing, enum request request) {
    switch (request) {
    case REQUEST_PLAYING:
        return 1;
    case REQUEST_NOT_PLAYING:
    case REQUEST_RELEASE:
        return 0;
    default:
        return playing;
    }
}

/* Whether a device with these keys is only volume keys (KEY_MUTE,
 * KEY_VOLUMEDOWN, KEY_VOLUMEUP), which keep working with the screen off while
 * something plays. KEYS is an EVIOCGBIT(EV_KEY) bitmap of SIZE bytes. */
static inline int lease_volume_only(const unsigned char *keys, size_t size) {
    int any = 0;
    for (size_t byte = 0; byte < size; byte++) {
        for (int bit = 0; bit < 8; bit++) {
            if (!(keys[byte] & (1u << bit))) continue;
            size_t code = byte * 8 + (size_t)bit;
            if (code != 113 && code != 114 && code != 115) return 0;
            any = 1;
        }
    }
    return any;
}

static inline enum lease lease_combine(enum lease a, enum lease b) {
    return a > b ? a : b;
}

/* Whether the idle screen-off timer stops (screen stays lit, or app blanks it). */
static inline int lease_keeps_screen_on(enum lease l) {
    return l >= LEASE_AWAKE;
}

/* Whether any lease is held that inhibits automatic deep sleep. */
static inline int lease_inhibits_deep_sleep(enum lease l) {
    return l != LEASE_NONE;
}

/* Backward-compatible alias for screen-on awake leases. */
static inline int lease_keeps_awake(enum lease l) {
    return lease_keeps_screen_on(l);
}

/* Whether automatic idle timeout should keep the device out of deep sleep
 * (turning the screen off instead when only inhibit-sleep or playing is held). */
static inline int lease_blocks_auto_sleep(enum lease l, int playing, int battery_low) {
    return !battery_low && (lease_inhibits_deep_sleep(l) || playing);
}

/* Whether an explicit manual sleep trigger (power key, FN menu Sleep, SIGUSR1,
 * power.sock `sleep`) stays in screen-off mode instead of suspending. Only
 * active background playback keeps lock-screen audio alive; inhibit-sleep and
 * awake never block manual sleep. */
static inline int lease_blocks_manual_sleep(int playing, int battery_low) {
    return !battery_low && playing;
}

/* Whether the backlight is off. */
static inline int lease_blanks(enum lease l) {
    return l == LEASE_DARK;
}

/* Whether the power key goes to the app instead of sleeping the device. */
static inline int lease_takes_power_key(enum lease l) {
    return l == LEASE_LIT || l == LEASE_DARK;
}

/* Whether the leases end for a nearly empty battery: on battery, with a known
 * charge at or below the threshold. */
static inline int lease_battery_low(int external, int percent) {
    return !external && percent >= 0 && percent <= LEASE_BATTERY_LOW;
}

/* Next poll() timeout bound from the post-inhibit grace period and any active
 * OTA-lock retry backoff. While an OTA retry backoff is pending, an already-
 * expired grace deadline must not collapse the poll timeout to 0. */
static inline long long lease_inhibit_wait_ms(long long now, long long inhibit_ended_at,
                                              long long grace_ms, long long ota_retry_at,
                                              long long max_wait) {
    long long wait = max_wait;
    if (ota_retry_at) {
        long long retry_rem = ota_retry_at - now;
        if (retry_rem < 0) retry_rem = 0;
        if (retry_rem < wait) wait = retry_rem;
    } else if (inhibit_ended_at) {
        long long grace_rem = grace_ms - (now - inhibit_ended_at);
        if (grace_rem < 0) grace_rem = 0;
        if (grace_rem < wait) wait = grace_rem;
    }
    return wait;
}

#endif
