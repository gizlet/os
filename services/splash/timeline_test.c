/* The splash's beats, sheen, bar and handoff over time (timeline.h). */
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
    CHECK(f.master == 0 && f.glow == 0 && f.draw == 0 && !f.done);
    CHECK(f.cursor_alpha == 0 && f.word_alpha == 0 && f.bar_alpha == 0);
    tl_frame_at(&tl, 0.10, &f);
    CHECK(f.cursor_alpha == 1 && f.master > 0 && f.master < 1);
    tl_frame_at(&tl, 0.35, &f);
    CHECK(f.master == 1 && f.draw > 0 && f.draw < 1 && f.cursor_slide > 0 && f.cursor_slide < 1);
    CHECK(f.scale > 0.94f && f.scale < 1);
    tl_frame_at(&tl, TL_BEAT1_END, &f);
    CHECK(f.draw == 1 && f.scale == 1 && f.cursor_slide == 1 && f.glow == 1);
    CHECK(f.word_alpha == 1 && f.bar_alpha == 1);
}

static void sheen_and_breath(void) {
    struct timeline tl;
    tl_init(&tl, "1024x768@60");
    struct tl_frame f;
    tl_frame_at(&tl, TL_BEAT1_END + 0.02, &f);
    CHECK(f.sheen < -1.0f);
    tl_frame_at(&tl, TL_SHEEN_START + TL_SHEEN_DUR * 0.5, &f);
    CHECK(f.sheen > 0.0f && f.sheen < 1.2f);
    tl_frame_at(&tl, TL_SHEEN_START + TL_SHEEN_DUR + 0.1, &f);
    CHECK(f.sheen < -1.0f);
    /* Second periodic sheen repeats every TL_SHEEN_PERIOD. */
    tl_frame_at(&tl, TL_SHEEN_START + TL_SHEEN_PERIOD + TL_SHEEN_DUR * 0.5, &f);
    CHECK(f.sheen > 0.0f && f.sheen < 1.2f);
    /* Cursor breathes smoothly without dropping to zero. */
    for (double t = TL_BEAT1_END; t < TL_BEAT1_END + 3.0; t += 0.1) {
        tl_frame_at(&tl, t, &f);
        CHECK(f.cursor_alpha >= 0.71f && f.cursor_alpha <= 1.01f);
        CHECK(f.cursor_pulse >= 0.27f && f.cursor_pulse <= 0.61f);
    }
}

static void progress(void) {
    struct timeline tl;
    tl_init(&tl, "640x480");
    run_to(&tl, 0.35);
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
    run_to(&tl, 2.02);
    tl_frame_at(&tl, 2.02, &f);
    CHECK(f.cursor_alpha == 1 && f.cursor_pulse == 1);
    CHECK(f.sheen > -0.6f && f.master == 1);
    tl_frame_at(&tl, 2.0 + TL_FINISH_HOLD + 0.10, &f);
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
    CHECK(f.draw == 1 && f.cursor_pulse == 1);
    tl_frame_at(&tl, TL_EARLIEST_HANDOFF + TL_FINISH, &f);
    CHECK(f.done);
}

static void commands(void) {
    struct tl_client c = {0};
    CHECK(tl_client_feed(&c, "fini", 4) == TL_CMD_NONE && !c.commanded);
    CHECK(tl_client_feed(&c, "sh\n", 3) == TL_CMD_FINISH && c.commanded);
    CHECK(tl_client_closed(&c) == TL_CMD_NONE);
    struct tl_client d = {0};
    CHECK(tl_client_feed(&d, "hello\nfinish\nstop\n", 18) == TL_CMD_STOP);
    struct tl_client e = {0};
    CHECK(tl_client_feed(&e, "status\n\n", 8) == TL_CMD_NONE && !e.commanded);
    CHECK(tl_client_closed(&e) == TL_CMD_FINISH);
    struct tl_client f = {0};
    char longer[TL_COMMAND_MAX + 16];
    memset(longer, 'x', sizeof(longer));
    memcpy(longer, "stop", 4);
    longer[sizeof(longer) - 1] = '\n';
    CHECK(tl_client_feed(&f, longer, sizeof(longer)) == TL_CMD_NONE && f.len == 0);
    CHECK(tl_client_feed(&f, "stop\n", 5) == TL_CMD_STOP);
    /* keepalive and status <msg> mark the client commanded so closing does not finish. */
    struct tl_client k = {0};
    CHECK(tl_client_feed(&k, "keepalive\n", 10) == TL_CMD_KEEPALIVE && k.commanded && k.keepalive && !k.has_status);
    CHECK(tl_client_closed(&k) == TL_CMD_NONE);
    struct tl_client s = {0};
    CHECK(tl_client_feed(&s, "status Resizing system partition...\n", 36) == TL_CMD_KEEPALIVE &&
          s.commanded && s.keepalive && s.has_status &&
          !strcmp(s.status, "Resizing system partition..."));
    CHECK(tl_client_closed(&s) == TL_CMD_NONE);
    /* Empty status argument is ignored just like bare status. */
    struct tl_client empty_s = {0};
    CHECK(tl_client_feed(&empty_s, "status   \n", 10) == TL_CMD_NONE && !empty_s.commanded && !empty_s.has_status);
    /* stop/finish still win over keepalive/status in the same buffer. */
    struct tl_client mixed = {0};
    CHECK(tl_client_feed(&mixed, "status Done\nfinish\n", 19) == TL_CMD_FINISH && mixed.has_status &&
          !strcmp(mixed.status, "Done"));
}

static void ending_by_itself(void) {
    CHECK(tl_auto_finish(1.0, false, -1) == NULL);
    CHECK(tl_auto_finish(1.2, false, 1.0) == NULL);
    CHECK(tl_auto_finish(1.0 + TL_PID_GRACE, false, 1.0) != NULL);
    CHECK(tl_auto_finish(5.0, true, 1.0) == NULL);
    CHECK(tl_auto_finish(TL_WATCHDOG - 0.01, true, -1) == NULL);
    CHECK(tl_auto_finish(TL_WATCHDOG, true, -1) != NULL);
    CHECK(tl_auto_finish(TL_WATCHDOG, false, -1) != NULL);
    struct timeline tl;
    tl_init(&tl, "640x480");
    /* keepalive disables the 45 s watchdog for long migrations, while explicit finish still works. */
    tl_keepalive(&tl, 2.0);
    CHECK(tl_auto_finish_for(&tl, 300.0, true, -1) == NULL);
    CHECK(tl_auto_finish_for(&tl, 300.0, false, -1) == NULL);
    tl_set_status(&tl, "  Migrating apps (3/10)...  ", 5.0);
    struct tl_frame f;
    tl_frame_at(&tl, 5.0, &f);
    CHECK(!strcmp(f.status, "Migrating apps (3/10)..."));
    tl_finish(&tl, TL_WATCHDOG);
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
    sheen_and_breath();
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
