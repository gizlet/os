/* What the boot splash shows at each moment: the three beats, the g_ mark's
 * stroke-on with pen-tip spark and periodic specular sheen, the geometric
 * wordmark, and the progress bar following real boot milestones. Pure
 * functions, tested on the computer running Bazel (timeline_test.c).
 *
 * Beat 1 (0-0.65 s): the midnight aurora veil fades in, the white cursor
 * ignites and slides right while the sun-yellow g strokes on with a glowing
 * tip spark, and the wordmark and hairline bar appear. Beat 2 (to the
 * handoff): the bar glides toward the ceiling of the latest milestone, the
 * cursor breathes softly, and a warm specular sheen sweeps across the g every
 * 2 seconds. Beat 3 (280 ms from the handoff): the bar fills with a sheen
 * sweep across the mark, holds briefly, and fades softly to black. `stop`
 * skips Beat 3: the splash clears the screen at once. */
#ifndef GIZLET_SPLASH_TIMELINE_H
#define GIZLET_SPLASH_TIMELINE_H

#include <math.h>
#include <stdbool.h>
#include <string.h>

#define TL_FADE_IN 0.22
#define TL_GLOW_IN 0.55
#define TL_BEAT1_END 0.65
/* A finish before this point waits for the g to be drawn. */
#define TL_EARLIEST_HANDOFF 0.66
#define TL_WORD_START 0.32
#define TL_WORD_FADE 0.30
#define TL_BAR_START 0.36
#define TL_BAR_FADE 0.28
#define TL_PROGRESS_START 0.40
/* Each second the bar covers this share of what is left to its ceiling. */
#define TL_PROGRESS_RATE 1.5
#define TL_SHEEN_START 0.72
#define TL_SHEEN_PERIOD 2.0
#define TL_SHEEN_DUR 0.75
#define TL_FINISH 0.28
#define TL_FINISH_FILL 0.13
#define TL_FINISH_HOLD 0.06

enum tl_milestone { TL_VAR, TL_DATA, TL_RELEASE, TL_MILESTONES };

/* The bar's ceiling before any milestone and after each. */
static const double tl_ceilings[TL_MILESTONES + 1] = {0.26, 0.46, 0.74, 0.90};

struct timeline {
    /* Seconds since the first frame each milestone was seen; negative until then. */
    double milestone_at[TL_MILESTONES];
    /* When Beat 3 starts; negative until the Launcher asks. */
    double handoff_at;
    double progress;
    double progress_at_handoff;
    double last_t;
    /* Disables the 45 s watchdog during long offline tasks such as storage migration. */
    bool keepalive;
    double keepalive_at;
    /* Optional on-screen progress message sent via `status <msg>`. */
    char status[64];
    /* The panel's mode for diagnostics, such as 640x480@60. */
    char mode[24];
};

struct tl_frame {
    /* Everything is multiplied by this (1: as drawn, 0: black). */
    float master;
    /* The layered aurora backdrop strength, 0 to 1. */
    float glow;
    /* How much of the g is drawn, 0 to 1, and its size relative to the final one. */
    float draw;
    float scale;
    float cursor_alpha;
    float cursor_slide;
    float cursor_pulse;
    /* Diagonal specular sheen sweep position (-0.6..1.6 when active, -2 when idle). */
    float sheen;
    float word_alpha;
    float bar_alpha;
    float progress;
    /* Optional status message displayed below the bar (empty during normal boot). */
    char status[64];
    /* Beat 3 is over: the screen is black. */
    bool done;
};

static inline double tl_clamp(double v, double lo, double hi) { return v < lo ? lo : v > hi ? hi : v; }
static inline double tl_ease_out(double x) {
    x = tl_clamp(x, 0, 1);
    return 1 - (1 - x) * (1 - x) * (1 - x);
}
static inline double tl_ease_in_out(double x) {
    x = tl_clamp(x, 0, 1);
    return x < 0.5 ? 4 * x * x * x : 1 - pow(-2 * x + 2, 3) / 2;
}

static inline void tl_init(struct timeline *tl, const char *mode) {
    memset(tl, 0, sizeof(*tl));
    for (int i = 0; i < TL_MILESTONES; i++)
        tl->milestone_at[i] = -1;
    tl->handoff_at = -1;
    tl->keepalive_at = -1;
    size_t n = strlen(mode);
    if (n >= sizeof(tl->mode))
        n = sizeof(tl->mode) - 1;
    memcpy(tl->mode, mode, n);
    tl->mode[n] = '\0';
}

static inline void tl_milestone(struct timeline *tl, enum tl_milestone which, double t) {
    if (tl->milestone_at[which] < 0)
        tl->milestone_at[which] = t;
}

/* Disables the 45 s watchdog for long early-boot operations such as storage migration. */
static inline void tl_keepalive(struct timeline *tl, double t) {
    tl->keepalive = true;
    tl->keepalive_at = t;
}

/* Copies a single-line printable ASCII status message into DST (at most DST_SIZE - 1 chars). */
static inline size_t tl_sanitize_status(char *dst, size_t dst_size, const char *src) {
    if (!dst_size)
        return 0;
    while (*src == ' ' || *src == '\t')
        src++;
    size_t len = 0;
    for (size_t i = 0; src[i] != '\0' && len + 1 < dst_size; i++) {
        unsigned char ch = (unsigned char)src[i];
        if (ch == '\r' || ch == '\n')
            break;
        dst[len++] = (ch >= 0x20 && ch <= 0x7e) ? (char)ch : ' ';
    }
    while (len > 0 && dst[len - 1] == ' ')
        len--;
    dst[len] = '\0';
    return len;
}

/* Sets the on-screen status message and refreshes the keepalive heartbeat. */
static inline void tl_set_status(struct timeline *tl, const char *msg, double t) {
    tl->keepalive = true;
    tl->keepalive_at = t;
    tl_sanitize_status(tl->status, sizeof(tl->status), msg ? msg : "");
}

/* The Launcher asked to finish at T: Beat 3 starts then, or once the g is drawn. */
static inline void tl_finish(struct timeline *tl, double t) {
    if (tl->handoff_at >= 0)
        return;
    tl->handoff_at = t < TL_EARLIEST_HANDOFF ? TL_EARLIEST_HANDOFF : t;
}

static inline bool tl_handing_off(const struct timeline *tl, double t) {
    return tl->handoff_at >= 0 && t >= tl->handoff_at;
}

static inline double tl_ceiling(const struct timeline *tl, double t) {
    int reached = 0;
    for (int i = 0; i < TL_MILESTONES; i++) {
        if (tl->milestone_at[i] >= 0 && tl->milestone_at[i] <= t)
            reached = i + 1;
    }
    return tl_ceilings[reached];
}

/* Moves the bar to time T, which never goes back. Below the handoff the bar
 * glides toward the ceiling of the latest milestone without reaching it; from
 * the handoff it fills in 130 ms. */
static inline void tl_advance(struct timeline *tl, double t) {
    if (t < tl->last_t)
        t = tl->last_t;
    double from = tl->last_t > TL_PROGRESS_START ? tl->last_t : TL_PROGRESS_START;
    tl->last_t = t;
    if (tl_handing_off(tl, t)) {
        if (tl->progress_at_handoff <= 0)
            tl->progress_at_handoff = tl->progress > 0 ? tl->progress : 1e-6;
        double p = tl->progress_at_handoff +
                   (1 - tl->progress_at_handoff) * tl_ease_out((t - tl->handoff_at) / TL_FINISH_FILL);
        if (p > tl->progress)
            tl->progress = p;
        return;
    }
    if (t <= from)
        return;
    double ceiling = tl_ceiling(tl, t);
    if (tl->progress < ceiling)
        tl->progress += (ceiling - tl->progress) * (1 - exp(-(t - from) * TL_PROGRESS_RATE));
}

/* ---- Commands and ending by itself ---- */

/* A Launcher too old to connect is noticed by its pid file: the splash
 * finishes this long after it appears without a connection. */
#define TL_PID_GRACE 0.3
/* The splash finishes this long after it starts in any case (unless keepalive is active). */
#define TL_WATCHDOG 45.0
#define TL_COMMAND_MAX 128
#define TL_STATUS_MAX 64

enum tl_command { TL_CMD_NONE, TL_CMD_KEEPALIVE, TL_CMD_FINISH, TL_CMD_STOP };

/* What one connection to the socket has sent so far. */
struct tl_client {
    char line[TL_COMMAND_MAX];
    int len;
    bool commanded;
    bool keepalive;
    bool has_status;
    char status[TL_STATUS_MAX];
};

/* Takes N bytes a client sent, one command a line; returns the strongest
 * command among the lines they complete (stop over finish over keepalive).
 * Unknown and overlong lines are ignored. */
static inline enum tl_command tl_client_feed(struct tl_client *c, const char *bytes, size_t n) {
    enum tl_command result = TL_CMD_NONE;
    for (size_t i = 0; i < n; i++) {
        if (bytes[i] != '\n') {
            /* One past the limit marks the line as too long. */
            if (c->len < TL_COMMAND_MAX)
                c->line[c->len++] = bytes[i];
            continue;
        }
        bool fits = c->len < TL_COMMAND_MAX;
        int len = fits ? c->len : TL_COMMAND_MAX - 1;
        if (fits && len > 0 && c->line[len - 1] == '\r')
            len--;
        c->line[len] = '\0';
        c->len = 0;
        if (fits && !strcmp(c->line, "stop")) {
            result = TL_CMD_STOP;
            c->commanded = true;
        } else if (fits && !strcmp(c->line, "finish")) {
            if (result < TL_CMD_FINISH)
                result = TL_CMD_FINISH;
            c->commanded = true;
        } else if (fits && !strcmp(c->line, "keepalive")) {
            if (result < TL_CMD_KEEPALIVE)
                result = TL_CMD_KEEPALIVE;
            c->keepalive = true;
            c->commanded = true;
        } else if (fits && !strncmp(c->line, "status ", 7)) {
            char sanitized[TL_STATUS_MAX];
            if (tl_sanitize_status(sanitized, sizeof(sanitized), c->line + 7) > 0) {
                memcpy(c->status, sanitized, sizeof(c->status));
                c->has_status = true;
                c->keepalive = true;
                c->commanded = true;
                if (result < TL_CMD_KEEPALIVE)
                    result = TL_CMD_KEEPALIVE;
            }
        }
    }
    return result;
}

/* A client closed its connection: a Launcher that goes away without a word
 * (it failed before opening the display) is done with the splash. */
static inline enum tl_command tl_client_closed(const struct tl_client *c) {
    return c->commanded ? TL_CMD_NONE : TL_CMD_FINISH;
}

/* Why the splash should finish by itself at T, or NULL: nobody has connected
 * since the Launcher's pid file appeared at PID_AT (negative: not yet), or the
 * watchdog (disabled while TL has keepalive active). */
static inline const char *tl_auto_finish_for(const struct timeline *tl, double t, bool connected, double pid_at) {
    if (!connected && pid_at >= 0 && t - pid_at >= TL_PID_GRACE)
        return "a Launcher started without the handoff";
    if ((!tl || !tl->keepalive) && t >= TL_WATCHDOG)
        return "no Launcher in time";
    return NULL;
}

static inline const char *tl_auto_finish(double t, bool connected, double pid_at) {
    return tl_auto_finish_for(NULL, t, connected, pid_at);
}

static inline void tl_frame_at(const struct timeline *tl, double t, struct tl_frame *f) {
    memset(f, 0, sizeof(*f));
    bool handoff = tl_handing_off(tl, t);
    f->master = (float)(t < TL_FADE_IN ? tl_ease_out(t / TL_FADE_IN) : 1.0);
    if (handoff) {
        double ft = (t - tl->handoff_at) / TL_FINISH;
        double hold = TL_FINISH_HOLD / TL_FINISH;
        if (t - tl->handoff_at >= TL_FINISH - 1e-9) {
            f->done = true;
            f->master = 0;
        } else if (ft > hold) {
            f->master = (float)(1 - tl_ease_in_out((ft - hold) / (1 - hold)));
        }
    }
    f->glow = (float)tl_ease_out(t / TL_GLOW_IN);
    f->draw = (float)tl_clamp((t - 0.12) / 0.48, 0, 1);
    f->scale = (float)(0.94 + 0.06 * tl_ease_out(f->draw));
    f->cursor_slide = (float)tl_clamp((t - 0.08) / 0.34, 0, 1);
    if (t < 0.10) {
        f->cursor_alpha = (float)tl_ease_out(t / 0.10);
        f->cursor_pulse = 0.85f * f->cursor_alpha;
    } else if (handoff) {
        f->cursor_alpha = 1.0f;
        f->cursor_pulse = 1.0f;
    } else if (t < TL_BEAT1_END) {
        f->cursor_alpha = 1.0f;
        f->cursor_pulse = 0.85f;
    } else {
        /* Gentle pocket-console breathing instead of harsh terminal blinking. */
        double breath = 0.5 + 0.5 * sin((t - TL_BEAT1_END) * 3.1);
        f->cursor_alpha = (float)(0.72 + 0.28 * breath);
        f->cursor_pulse = (float)(0.28 + 0.32 * breath);
    }
    f->sheen = -2.0f;
    if (handoff) {
        double sp = tl_clamp((t - tl->handoff_at) / 0.16, 0, 1);
        f->sheen = (float)(-0.5 + sp * 2.1);
    } else if (t >= TL_SHEEN_START) {
        double cycle = fmod(t - TL_SHEEN_START, TL_SHEEN_PERIOD);
        if (cycle < TL_SHEEN_DUR)
            f->sheen = (float)(-0.6 + (cycle / TL_SHEEN_DUR) * 2.2);
    }
    f->word_alpha = (float)tl_ease_out((t - TL_WORD_START) / TL_WORD_FADE);
    f->bar_alpha = (float)tl_ease_out((t - TL_BAR_START) / TL_BAR_FADE);
    f->progress = (float)tl->progress;
    memcpy(f->status, tl->status, sizeof(f->status));
}

#endif
