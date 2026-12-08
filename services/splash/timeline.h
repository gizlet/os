/* What the boot splash shows at each moment: the four beats, the fake
 * coding stream and the progress bar, from the time since the first frame
 * and the boot milestones seen so far. Pure functions, tested on the
 * computer running Bazel (timeline_test.c).
 *
 * Beat 1 (0-0.45 s): the white cursor blinks twice and slides right while
 * the sun-yellow g strokes on. Beat 2 (to the handoff): four lines of fake
 * code type out under the mark, each ending in a green [OK], and the bar
 * glides toward the ceiling of the latest milestone. Beat 3 (260 ms from
 * the handoff): the current line settles, `ready g_ -> launcher` appears,
 * the bar fills, and after an 80 ms hold the frame fades to black in 180 ms.
 * `stop` skips Beat 3: the splash clears the screen at once. */
#ifndef GIZLET_SPLASH_TIMELINE_H
#define GIZLET_SPLASH_TIMELINE_H

#include <math.h>
#include <stdbool.h>
#include <string.h>

#define TL_FADE_IN 0.12
#define TL_BEAT1_END 0.45
/* A finish before this point waits for the g to be drawn. */
#define TL_EARLIEST_HANDOFF 0.46
#define TL_STREAM_START 0.42
#define TL_STREAM_FADE 0.18
#define TL_BAR_START 0.30
#define TL_BAR_FADE 0.25
#define TL_PROGRESS_START 0.35
/* Each second the bar covers this share of what is left to its ceiling. */
#define TL_PROGRESS_RATE 1.4
#define TL_FINISH 0.26
#define TL_FINISH_FILL 0.14
#define TL_FINISH_HOLD 0.08
/* A line types out over this share of its time and shows [OK] from the next. */
#define TL_TYPE_SHARE 0.72
#define TL_OK_SHARE 0.84
#define TL_VISIBLE 4

enum tl_milestone { TL_VAR, TL_DATA, TL_RELEASE, TL_MILESTONES };

/* The bar's ceiling before any milestone and after each. */
static const double tl_ceilings[TL_MILESTONES + 1] = {0.26, 0.46, 0.72, 0.88};

struct tl_line {
    const char *verb;
    const char *target;
    /* NULL on the init line: the panel's mode goes there. */
    const char *arg;
    bool ok;
    double seconds;
};

/* The core sequence, then lines for a slow boot (a first boot growing the
 * data partition, e2fsck); past the end the slow lines repeat. */
static const struct tl_line tl_script[] = {
    {"$", "gizlet", "--boot --pocket", false, 0.30},
    {"init", "rk3326.vop2", NULL, true, 0.34},
    {"load", "panfrost.gles3", "mali-g31", true, 0.34},
    {"mount", "/data", ":: ext4", true, 0.38},
    {"bind", "profile/home", "default", true, 0.34},
    {"link", "runtime.1", "mesa+raylib", true, 0.38},
    {"warm", "shaders[0x1f]", "es3.0", true, 0.36},
    {"sync", "joypad.evdev", "ABXY", true, 0.34},
    {"check", "card.blocks", "meta_bg", true, 0.52},
    {"grow", "ext4.groups", "noinit_itable", true, 0.56},
    {"index", "cartridges", "*.gzl", true, 0.48},
    {"tune", "schedutil", "600MHz", true, 0.48},
    {"seed", "glyph.atlas", "gizlet.sans", true, 0.50},
    {"boot", "gizlet.launcher", "drm/kms", true, 0.52},
};
#define TL_SCRIPT_LINES ((int)(sizeof(tl_script) / sizeof(tl_script[0])))
#define TL_LOOP_FIRST 8
#define TL_LOOP_LINES 5

static const struct tl_line tl_ready = {"ready", "g_ -> launcher", "", true, 0.0};

static inline const struct tl_line *tl_script_line(int index) {
    if (index < TL_SCRIPT_LINES)
        return &tl_script[index];
    return &tl_script[TL_LOOP_FIRST + (index - TL_SCRIPT_LINES) % TL_LOOP_LINES];
}

struct timeline {
    /* Seconds since the first frame each milestone was seen; negative until then. */
    double milestone_at[TL_MILESTONES];
    /* When Beat 3 starts; negative until the Launcher asks. */
    double handoff_at;
    double progress;
    double progress_at_handoff;
    double last_t;
    /* The panel's mode for the init line, such as 640x480@60. */
    char mode[24];
};

/* One visible line of the stream. */
struct tl_row {
    const struct tl_line *line;
    /* The position in the stream, so a row that scrolls is redrawn. */
    int index;
    /* Characters shown, or -1 for the whole line. */
    int typed;
    bool ok;
    bool caret;
    float alpha;
};

struct tl_frame {
    /* Everything is multiplied by this (1: as drawn, 0: black). */
    float master;
    /* The cobalt glow behind the mark, 0 to 1. */
    float glow;
    /* How much of the g is drawn, 0 to 1, and its size relative to the final one. */
    float draw;
    float scale;
    float cursor_alpha;
    float cursor_slide;
    float cursor_pulse;
    float stream_alpha;
    int rows;
    struct tl_row row[TL_VISIBLE];
    float bar_alpha;
    float progress;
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
 * the handoff it fills in 140 ms. */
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

/* Fills ROW with the visible lines of the stream at stream time S (seconds
 * since it started), or frozen at the handoff with the ready line. */
static inline int tl_stream(const struct timeline *tl, double t, struct tl_row *row) {
    bool handoff = tl_handing_off(tl, t);
    double s = (handoff ? tl->handoff_at : t) - TL_STREAM_START;
    if (s <= 0)
        return 0;
    /* The line typing now and how far it is. */
    int index = 0;
    double start = 0;
    for (;;) {
        double seconds = tl_script_line(index)->seconds;
        if (s < start + seconds || index >= 100000)
            break;
        start += seconds;
        index++;
    }
    double local = (s - start) / tl_script_line(index)->seconds;
    int last = index + (handoff ? 1 : 0);
    int first = last - (TL_VISIBLE - 1);
    if (first < 0)
        first = 0;
    int rows = 0;
    for (int i = first; i <= last; i++) {
        struct tl_row *r = &row[rows++];
        bool ready = handoff && i == last;
        r->line = ready ? &tl_ready : tl_script_line(i);
        r->index = i;
        bool current = !handoff && i == index;
        bool done = !current || local >= TL_OK_SHARE;
        r->typed = -1;
        if (current && !done) {
            r->typed = (int)(tl_clamp(local / TL_TYPE_SHARE, 0, 1) * 1000);
        }
        r->ok = done && r->line->ok;
        r->caret = current && !done;
        r->alpha = 0;
    }
    static const float age_alpha[TL_VISIBLE] = {1.0f, 0.66f, 0.38f, 0.18f};
    for (int i = 0; i < rows; i++)
        row[i].alpha = age_alpha[rows - 1 - i];
    return rows;
}

/* The number of characters of a typed share (r->typed in thousandths) of a
 * line LENGTH characters long: at least one. */
static inline int tl_typed_chars(int typed, int length) {
    if (typed < 0)
        return length;
    int n = (int)((long)typed * length / 1000);
    return n < 1 ? 1 : n > length ? length : n;
}

/* Whether a line of the stream is being typed at T, for the cursor's glow. */
static inline bool tl_typing(const struct tl_frame *f) {
    return f->rows > 0 && f->row[f->rows - 1].caret &&
           f->row[f->rows - 1].typed >= 0 && f->row[f->rows - 1].typed < 1000;
}

/* ---- Commands and ending by itself ---- */

/* A Launcher too old to connect is noticed by its pid file: the splash
 * finishes this long after it appears without a connection. */
#define TL_PID_GRACE 0.3
/* The splash finishes this long after it starts in any case. */
#define TL_WATCHDOG 45.0
#define TL_COMMAND_MAX 32

enum tl_command { TL_CMD_NONE, TL_CMD_FINISH, TL_CMD_STOP };

/* What one connection to the socket has sent so far. */
struct tl_client {
    char line[TL_COMMAND_MAX];
    int len;
    bool commanded;
};

/* Takes N bytes a client sent, one command a line; returns the strongest
 * command among the lines they complete (stop over finish). Unknown and
 * overlong lines are ignored. */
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
        c->line[fits ? c->len : TL_COMMAND_MAX - 1] = '\0';
        c->len = 0;
        if (fits && !strcmp(c->line, "stop")) {
            result = TL_CMD_STOP;
            c->commanded = true;
        } else if (fits && !strcmp(c->line, "finish")) {
            if (result == TL_CMD_NONE)
                result = TL_CMD_FINISH;
            c->commanded = true;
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
 * watchdog. */
static inline const char *tl_auto_finish(double t, bool connected, double pid_at) {
    if (!connected && pid_at >= 0 && t - pid_at >= TL_PID_GRACE)
        return "a Launcher started without the handoff";
    if (t >= TL_WATCHDOG)
        return "no Launcher in time";
    return NULL;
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
    f->glow = (float)tl_ease_out(t / TL_BEAT1_END);
    f->draw = (float)tl_clamp((t - 0.14) / 0.32, 0, 1);
    f->scale = (float)(0.96 + 0.04 * tl_ease_out(f->draw));
    f->cursor_slide = (float)tl_clamp((t - 0.12) / 0.24, 0, 1);
    f->stream_alpha = (float)tl_ease_out((t - TL_STREAM_START) / TL_STREAM_FADE);
    f->rows = tl_stream(tl, t, f->row);
    if (t < 0.14) {
        /* Two quick blinks. */
        f->cursor_alpha = (t < 0.06 || t >= 0.10) ? 1.0f : 0.0f;
    } else if (handoff) {
        f->cursor_alpha = 1;
        f->cursor_pulse = 1;
    } else if (t < TL_BEAT1_END) {
        f->cursor_alpha = 1;
    } else {
        /* A terminal cursor's blink, glowing while a line types. */
        double cycle = fmod(t - TL_BEAT1_END, 0.68);
        bool typing = tl_typing(f);
        f->cursor_alpha = (typing || cycle < 0.44) ? 1.0f : 0.28f;
        f->cursor_pulse = typing ? 0.7f : 0.0f;
    }
    f->bar_alpha = (float)tl_ease_out((t - TL_BAR_START) / TL_BAR_FADE);
    f->progress = (float)tl->progress;
}

#endif
