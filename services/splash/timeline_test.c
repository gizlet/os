/* The splash's beats, stream and bar over time (timeline.h). */
#include <stdio.h>
#include <stdlib.h>

#include "timeline.h"

static int failures;

#define CHECK(cond)                                                                                                    \
    do {                                                                                                               \
        if (!(cond)) {                                                                                                 \
            fprintf(stderr, "%s:%d: %s\n", __FILE__, __LINE__, #cond);                                                 \
            failures++;                                                                                                \
        }                                                                                                              \
    } while (0)

/* Runs TL frame by frame from its last time to T, as the splash does. */
static void run_to(struct timeline *tl, double t) {
    for (double at = tl->last_t; at < t; at += 1.0 / 60)
        tl_advance(tl, at);
    tl_advance(tl, t);
}

static void beat_one(void) {
    struct timeline tl;
    tl_init(&tl, "640x480@60");
    struct tl_frame f;
    tl_frame_at(&tl, 0, &f);
    CHECK(f.master == 0 && f.glow == 0 && f.draw == 0 && f.rows == 0 && !f.done);
    CHECK(f.cursor_alpha == 1);
    tl_frame_at(&tl, 0.08, &f);
    CHECK(f.cursor_alpha == 0);
    tl_frame_at(&tl, 0.12, &f);
    CHECK(f.master == 1 && f.cursor_alpha == 1);
    tl_frame_at(&tl, 0.30, &f);
    CHECK(f.draw > 0 && f.draw < 1 && f.cursor_slide > 0 && f.cursor_slide < 1);
    CHECK(f.scale > 0.96f && f.scale < 1);
    tl_frame_at(&tl, 0.46, &f);
    CHECK(f.draw == 1 && f.scale == 1 && f.cursor_slide == 1 && f.glow == 1);
    CHECK(f.rows == 1 && f.row[0].line == &tl_script[0] && f.row[0].caret);
}

static void stream(void) {
    struct timeline tl;
    tl_init(&tl, "1024x768@60");
    struct tl_frame f;
    /* The first line types out, then shows no [OK] (it is the prompt). */
    tl_frame_at(&tl, TL_STREAM_START + 0.05, &f);
    CHECK(f.rows == 1 && f.row[0].typed > 0 && f.row[0].typed < 1000 && f.row[0].caret);
    tl_frame_at(&tl, TL_STREAM_START + 0.29, &f);
    CHECK(f.rows == 1 && !f.row[0].caret && !f.row[0].ok && f.row[0].typed == -1);
    /* Past the first four lines only the latest four show, older ones fainter. */
    double s = 0;
    for (int i = 0; i < 6; i++)
        s += tl_script[i].seconds;
    tl_frame_at(&tl, TL_STREAM_START + s + 0.01, &f);
    CHECK(f.rows == TL_VISIBLE);
    CHECK(f.row[3].index == 6 && f.row[3].caret && f.row[0].index == 3);
    CHECK(f.row[0].alpha < f.row[1].alpha && f.row[1].alpha < f.row[2].alpha && f.row[3].alpha == 1);
    CHECK(f.row[2].ok && f.row[0].ok);
    CHECK(tl_typing(&f));
    CHECK(f.cursor_pulse > 0 && f.cursor_alpha == 1);
    /* A slow boot keeps typing new lines through the loop. */
    tl_frame_at(&tl, 30, &f);
    CHECK(f.rows == TL_VISIBLE && f.row[3].index > TL_SCRIPT_LINES);
    const struct tl_line *last = f.row[3].line;
    CHECK(last >= &tl_script[TL_LOOP_FIRST] && last < &tl_script[TL_LOOP_FIRST + TL_LOOP_LINES]);
    CHECK(tl_script_line(TL_SCRIPT_LINES) == &tl_script[TL_LOOP_FIRST]);
    CHECK(tl_script_line(TL_SCRIPT_LINES + TL_LOOP_LINES) == &tl_script[TL_LOOP_FIRST]);
    CHECK(tl_typed_chars(-1, 30) == 30 && tl_typed_chars(0, 30) == 1 && tl_typed_chars(500, 30) == 15 &&
          tl_typed_chars(1000, 30) == 30);
}

static void progress(void) {
    struct timeline tl;
    tl_init(&tl, "640x480");
    run_to(&tl, 0.3);
    CHECK(tl.progress == 0);
    /* Without milestones the bar never passes its first ceiling. */
    run_to(&tl, 20);
    CHECK(tl.progress > 0.25 && tl.progress < tl_ceilings[0]);
    double before = tl.progress;
    tl_milestone(&tl, TL_VAR, 20);
    tl_milestone(&tl, TL_VAR, 25);
    CHECK(tl.milestone_at[TL_VAR] == 20);
    run_to(&tl, 20.1);
    /* No jump: a frame moves the bar a little. */
    CHECK(tl.progress > before && tl.progress - before < 0.05);
    run_to(&tl, 40);
    CHECK(tl.progress < tl_ceilings[1]);
    tl_milestone(&tl, TL_DATA, 40);
    tl_milestone(&tl, TL_RELEASE, 40);
    run_to(&tl, 60);
    CHECK(tl.progress > 0.85 && tl.progress < tl_ceilings[3]);
    double held = tl.progress;
    tl_advance(&tl, 10);
    CHECK(tl.progress == held);
    tl_finish(&tl, 60);
    run_to(&tl, 60 + TL_FINISH_FILL / 2);
    CHECK(tl.progress > held && tl.progress < 1);
    run_to(&tl, 60 + TL_FINISH_FILL);
    CHECK(tl.progress > 0.999);
}

static void milestones_in_order(void) {
    /* A typical cold boot: each milestone raises the ceiling, the bar only moves forward. */
    struct timeline tl;
    tl_init(&tl, "640x480");
    double last = 0;
    for (int i = 0; i < 400; i++) {
        double t = i / 100.0;
        if (t >= 0.9)
            tl_milestone(&tl, TL_VAR, t);
        if (t >= 1.95)
            tl_milestone(&tl, TL_DATA, t);
        if (t >= 2.85)
            tl_milestone(&tl, TL_RELEASE, t);
        tl_advance(&tl, t);
        CHECK(tl.progress >= last);
        CHECK(tl.progress < tl_ceiling(&tl, t));
        last = tl.progress;
    }
    CHECK(last > 0.6);
}

static void handoff(void) {
    struct timeline tl;
    tl_init(&tl, "640x480@60");
    run_to(&tl, 2.0);
    tl_finish(&tl, 2.0);
    tl_finish(&tl, 3.0);
    CHECK(tl.handoff_at == 2.0);
    struct tl_frame f;
    tl_frame_at(&tl, 1.99, &f);
    struct tl_row typing = f.row[f.rows - 1];
    run_to(&tl, 2.01);
    tl_frame_at(&tl, 2.01, &f);
    /* The current line settles with [OK] and the ready line follows it. */
    CHECK(f.rows == TL_VISIBLE);
    CHECK(f.row[3].line == &tl_ready && f.row[3].ok && !f.row[3].caret && f.row[3].typed == -1);
    CHECK(f.row[2].index == typing.index && f.row[2].typed == -1 && (f.row[2].ok || !f.row[2].line->ok));
    CHECK(f.cursor_alpha == 1 && f.cursor_pulse == 1);
    CHECK(f.master == 1);
    /* Frozen: the stream does not go on during Beat 3. */
    struct tl_frame later;
    tl_frame_at(&tl, 2.07, &later);
    CHECK(later.rows == f.rows && later.row[3].line == &tl_ready && later.row[2].index == typing.index);
    CHECK(later.master == 1);
    tl_frame_at(&tl, 2.0 + TL_FINISH_HOLD + 0.09, &f);
    CHECK(f.master > 0 && f.master < 1 && !f.done);
    run_to(&tl, 2.0 + TL_FINISH);
    tl_frame_at(&tl, 2.0 + TL_FINISH, &f);
    CHECK(f.done && f.master == 0 && f.progress > 0.999);
}

static void early_finish(void) {
    /* A Launcher that is ready during Beat 1 waits for the g to be drawn. */
    struct timeline tl;
    tl_init(&tl, "640x480");
    tl_finish(&tl, 0.2);
    CHECK(tl.handoff_at == TL_EARLIEST_HANDOFF);
    struct tl_frame f;
    tl_frame_at(&tl, 0.3, &f);
    CHECK(!f.done && f.draw < 1);
    tl_frame_at(&tl, TL_EARLIEST_HANDOFF + 0.01, &f);
    CHECK(f.draw == 1 && f.rows >= 1 && f.row[f.rows - 1].line == &tl_ready);
    tl_frame_at(&tl, TL_EARLIEST_HANDOFF + TL_FINISH, &f);
    CHECK(f.done);
}

static void commands(void) {
    struct tl_client c = {0};
    /* A command split across reads counts once its line ends. */
    CHECK(tl_client_feed(&c, "fini", 4) == TL_CMD_NONE && !c.commanded);
    CHECK(tl_client_feed(&c, "sh\n", 3) == TL_CMD_FINISH && c.commanded);
    CHECK(tl_client_closed(&c) == TL_CMD_NONE);
    /* Stop wins over finish in the same read; unknown lines do nothing. */
    struct tl_client d = {0};
    CHECK(tl_client_feed(&d, "hello\nfinish\nstop\n", 18) == TL_CMD_STOP);
    struct tl_client e = {0};
    CHECK(tl_client_feed(&e, "status\n\n", 8) == TL_CMD_NONE && !e.commanded);
    /* A Launcher that goes away without a word counts as finish. */
    CHECK(tl_client_closed(&e) == TL_CMD_FINISH);
    /* An overlong line is dropped whole, even when it starts like a command. */
    struct tl_client f = {0};
    char longer[80];
    memset(longer, 'x', sizeof(longer));
    memcpy(longer, "stop", 4);
    longer[sizeof(longer) - 1] = '\n';
    CHECK(tl_client_feed(&f, longer, sizeof(longer)) == TL_CMD_NONE && f.len == 0);
    CHECK(tl_client_feed(&f, "stop\n", 5) == TL_CMD_STOP);
}

static void ending_by_itself(void) {
    /* A Launcher's pid file with nobody connected: finish after the grace period. */
    CHECK(tl_auto_finish(1.0, false, -1) == NULL);
    CHECK(tl_auto_finish(1.2, false, 1.0) == NULL);
    CHECK(tl_auto_finish(1.0 + TL_PID_GRACE, false, 1.0) != NULL);
    /* A connected Launcher sends finish itself. */
    CHECK(tl_auto_finish(5.0, true, 1.0) == NULL);
    /* The watchdog, connected or not. */
    CHECK(tl_auto_finish(TL_WATCHDOG - 0.01, true, -1) == NULL);
    CHECK(tl_auto_finish(TL_WATCHDOG, true, -1) != NULL);
    CHECK(tl_auto_finish(TL_WATCHDOG, false, -1) != NULL);
    /* After the watchdog's finish the frame ends black within Beat 3. */
    struct timeline tl;
    tl_init(&tl, "640x480");
    tl_finish(&tl, TL_WATCHDOG);
    struct tl_frame f;
    tl_frame_at(&tl, TL_WATCHDOG + TL_FINISH, &f);
    CHECK(f.done);
}

static void long_mode(void) {
    struct timeline tl;
    tl_init(&tl, "12345678901234567890123456789012345");
    CHECK(strlen(tl.mode) == sizeof(tl.mode) - 1);
}

int main(void) {
    beat_one();
    stream();
    progress();
    milestones_in_order();
    handoff();
    early_finish();
    commands();
    ending_by_itself();
    long_mode();
    if (failures) {
        fprintf(stderr, "%d checks failed\n", failures);
        return 1;
    }
    puts("timeline: all checks passed");
    return 0;
}
