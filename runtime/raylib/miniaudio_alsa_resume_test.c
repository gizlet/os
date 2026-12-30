/*
 * Host unit tests for miniaudio's patched ALSA suspend/resume and error
 * recovery state machine (third_party/raylib/patches/raylib-alsa-resume.patch).
 *
 * Compiles the real patched miniaudio.h with its ALSA backend enabled and
 * drives ma_device_wait__alsa(), ma_device_write__alsa(), and
 * ma_device_read__alsa() against mocked snd_pcm_* function pointers.
 */
#include <assert.h>
#include <errno.h>
#include <poll.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

/* Linux-specific errnos not defined in macOS <errno.h>. */
#ifndef EBADFD
#define EBADFD 77
#endif
#ifndef ESTRPIPE
#define ESTRPIPE 86
#endif

#define MA_NO_DECODING
#define MA_NO_ENCODING
#define MA_NO_ENGINE
#define MA_NO_NODE_GRAPH
#define MA_NO_RESOURCE_MANAGER
#define MA_NO_GENERATION
#define MA_ENABLE_ONLY_SPECIFIC_BACKENDS
#define MA_ENABLE_ALSA
#define MA_SUPPORT_ALSA
#define MINIAUDIO_IMPLEMENTATION

#include "runtime/miniaudio_patched.h"

#define MAX_SCRIPT 16
#define MAX_EVENTS 64

typedef struct {
    const char *events[MAX_EVENTS];
    int event_count;

    ma_snd_pcm_state_t state;
    ma_snd_pcm_state_t state_after_recover;
    ma_snd_pcm_state_t state_after_write;
    bool change_state_on_write;

    /* Poll revents sequence returned by snd_pcm_poll_descriptors_revents(). */
    unsigned short poll_revents[MAX_SCRIPT];
    int poll_ret[MAX_SCRIPT];
    int poll_len;
    int poll_calls;

    /* snd_pcm_writei() / snd_pcm_readi() return sequence. */
    ma_snd_pcm_sframes_t io_ret[MAX_SCRIPT];
    int io_len;
    int io_calls;

    /* snd_pcm_recover() return sequence & last err arg. */
    int recover_ret[MAX_SCRIPT];
    int recover_len;
    int recover_calls;
    int recover_last_err;
    int recover_last_silent;

    /* snd_pcm_start() return sequence & state transition. */
    int start_ret[MAX_SCRIPT];
    int start_len;
    int start_calls;
    ma_snd_pcm_state_t state_after_start;
    bool change_state_on_start;
} MockPcm;

static void record_event(MockPcm *m, const char *ev)
{
    assert(m->event_count < MAX_EVENTS);
    m->events[m->event_count++] = ev;
}

static void assert_events(const MockPcm *m, const char *const *expected, int n)
{
    if (m->event_count != n) {
        fprintf(stderr, "event count mismatch: got %d, expected %d\n", m->event_count, n);
        for (int i = 0; i < m->event_count; i++) {
            fprintf(stderr, "  got[%d] = %s\n", i, m->events[i]);
        }
        assert(m->event_count == n);
    }
    for (int i = 0; i < n; i++) {
        if (strcmp(m->events[i], expected[i]) != 0) {
            fprintf(stderr, "event[%d] mismatch: got '%s', expected '%s'\n", i, m->events[i], expected[i]);
            assert(strcmp(m->events[i], expected[i]) == 0);
        }
    }
}

static int mock_snd_pcm_poll_descriptors_revents(
    ma_snd_pcm_t *pcm, struct pollfd *pfds, unsigned int nfds, unsigned short *revents)
{
    MockPcm *m = (MockPcm *)pcm;
    (void)pfds;
    assert(nfds == 1);
    record_event(m, "poll_revents");
    assert(m->poll_calls < m->poll_len);
    int idx = m->poll_calls++;
    *revents = m->poll_revents[idx];
    return m->poll_ret[idx];
}

static ma_snd_pcm_state_t mock_snd_pcm_state(ma_snd_pcm_t *pcm)
{
    MockPcm *m = (MockPcm *)pcm;
    record_event(m, "state");
    return m->state;
}

static ma_snd_pcm_sframes_t mock_snd_pcm_writei(
    ma_snd_pcm_t *pcm, const void *buffer, ma_snd_pcm_uframes_t size)
{
    MockPcm *m = (MockPcm *)pcm;
    (void)buffer;
    (void)size;
    record_event(m, "writei");
    assert(m->io_calls < m->io_len);
    ma_snd_pcm_sframes_t ret = m->io_ret[m->io_calls++];
    if (ret > 0 && m->change_state_on_write) {
        m->state = m->state_after_write;
    }
    return ret;
}

static ma_snd_pcm_sframes_t mock_snd_pcm_readi(
    ma_snd_pcm_t *pcm, void *buffer, ma_snd_pcm_uframes_t size)
{
    MockPcm *m = (MockPcm *)pcm;
    (void)buffer;
    (void)size;
    record_event(m, "readi");
    assert(m->io_calls < m->io_len);
    return m->io_ret[m->io_calls++];
}

static int mock_snd_pcm_recover(ma_snd_pcm_t *pcm, int err, int silent)
{
    MockPcm *m = (MockPcm *)pcm;
    record_event(m, "recover");
    m->recover_last_err = err;
    m->recover_last_silent = silent;
    assert(m->recover_calls < m->recover_len);
    int ret = m->recover_ret[m->recover_calls++];
    if (ret >= 0) {
        m->state = m->state_after_recover;
    }
    return ret;
}

static int mock_snd_pcm_start(ma_snd_pcm_t *pcm)
{
    MockPcm *m = (MockPcm *)pcm;
    record_event(m, "start");
    assert(m->start_calls < m->start_len);
    int ret = m->start_ret[m->start_calls++];
    if (ret >= 0 && m->change_state_on_start) {
        m->state = m->state_after_start;
    }
    return ret;
}

typedef struct {
    ma_context ctx;
    ma_device dev;
    struct pollfd playback_pfds[2];
    struct pollfd capture_pfds[2];
    int wakeup_pipe[2];
    int ready_pipe[2];
} Harness;

static void harness_init(Harness *h, MockPcm *pcm)
{
    memset(h, 0, sizeof(*h));
    assert(pipe(h->wakeup_pipe) == 0);
    assert(pipe(h->ready_pipe) == 0);
    /* Keep ready_pipe[0] permanently readable so poll() returns immediately. */
    char byte = 1;
    assert(write(h->ready_pipe[1], &byte, 1) == 1);

    h->ctx.backend = ma_backend_alsa;
    h->ctx.pLog = NULL;
    h->ctx.alsa.snd_pcm_poll_descriptors_revents = (ma_proc)mock_snd_pcm_poll_descriptors_revents;
    h->ctx.alsa.snd_pcm_state = (ma_proc)mock_snd_pcm_state;
    h->ctx.alsa.snd_pcm_writei = (ma_proc)mock_snd_pcm_writei;
    h->ctx.alsa.snd_pcm_readi = (ma_proc)mock_snd_pcm_readi;
    h->ctx.alsa.snd_pcm_recover = (ma_proc)mock_snd_pcm_recover;
    h->ctx.alsa.snd_pcm_start = (ma_proc)mock_snd_pcm_start;

    h->dev.pContext = &h->ctx;
    ma_device__set_state(&h->dev, ma_device_state_started);

    h->playback_pfds[0].fd = h->wakeup_pipe[0];
    h->playback_pfds[0].events = POLLIN;
    h->playback_pfds[1].fd = h->ready_pipe[0];
    h->playback_pfds[1].events = POLLIN;
    h->dev.alsa.pPCMPlayback = (ma_ptr)pcm;
    h->dev.alsa.pPollDescriptorsPlayback = h->playback_pfds;
    h->dev.alsa.pollDescriptorCountPlayback = 1;

    h->capture_pfds[0].fd = h->wakeup_pipe[0];
    h->capture_pfds[0].events = POLLIN;
    h->capture_pfds[1].fd = h->ready_pipe[0];
    h->capture_pfds[1].events = POLLIN;
    h->dev.alsa.pPCMCapture = (ma_ptr)pcm;
    h->dev.alsa.pPollDescriptorsCapture = h->capture_pfds;
    h->dev.alsa.pollDescriptorCountCapture = 1;
}

static void harness_close(Harness *h)
{
    close(h->wakeup_pipe[0]);
    close(h->wakeup_pipe[1]);
    close(h->ready_pipe[0]);
    close(h->ready_pipe[1]);
}

/*
 * Test 1a: dmix playback suspend/resume (-ESTRPIPE).
 * dmix reports POLLERR only (no POLLOUT) with state SUSPENDED -> wait breaks ->
 * writei returns -ESTRPIPE -> recover() moves stream to PREPARED -> skips
 * poll() and calls writei() directly -> still PREPARED (1 period < 2*period
 * start_threshold) -> calls snd_pcm_start() -> RUNNING.
 */
static void test_playback_estrpipe_dmix_recover_skip_wait_write_start(void)
{
    MockPcm m = {
        .state = MA_SND_PCM_STATE_SUSPENDED,
        .state_after_recover = MA_SND_PCM_STATE_PREPARED,
        .poll_revents = { POLLERR },
        .poll_ret = { 0 },
        .poll_len = 1,
        .io_ret = { -ESTRPIPE, 256 },
        .io_len = 2,
        .recover_ret = { 0 },
        .recover_len = 1,
        .start_ret = { 0 },
        .start_len = 1,
        .state_after_start = MA_SND_PCM_STATE_RUNNING,
        .change_state_on_start = true,
    };
    Harness h;
    harness_init(&h, &m);

    int16_t frames[256 * 2] = { 0 };
    ma_uint32 written = 0;
    ma_result res = ma_device_write__alsa(&h.dev, frames, 256, &written);
    assert(res == MA_SUCCESS);
    assert(written == 256);
    assert(m.recover_last_err == -ESTRPIPE);
    assert(m.recover_last_silent == MA_TRUE);
    assert(m.state == MA_SND_PCM_STATE_RUNNING);
    assert(m.poll_calls == 1); /* poll was skipped after recover */

    const char *expected[] = {
        "poll_revents", "state", "writei", "recover", "writei", "state", "start"
    };
    assert_events(&m, expected, 7);
    harness_close(&h);
}

/*
 * Test 1b: hw playback suspend/resume where snd_pcm_recover() resumes directly
 * into RUNNING (or writei auto-starts the stream): snd_pcm_start() is not called.
 */
static void test_playback_estrpipe_already_running_no_extra_start(void)
{
    MockPcm m = {
        .state = MA_SND_PCM_STATE_SUSPENDED,
        .state_after_recover = MA_SND_PCM_STATE_RUNNING,
        .poll_revents = { POLLOUT | POLLERR },
        .poll_ret = { 0 },
        .poll_len = 1,
        .io_ret = { -ESTRPIPE, 256 },
        .io_len = 2,
        .recover_ret = { 0 },
        .recover_len = 1,
        .start_len = 0,
    };
    Harness h;
    harness_init(&h, &m);

    int16_t frames[256 * 2] = { 0 };
    ma_uint32 written = 0;
    ma_result res = ma_device_write__alsa(&h.dev, frames, 256, &written);
    assert(res == MA_SUCCESS);
    assert(written == 256);
    assert(m.start_calls == 0);

    const char *expected[] = {
        "poll_revents", "state", "writei", "recover", "writei", "state"
    };
    assert_events(&m, expected, 6);
    harness_close(&h);
}

/*
 * Test 1c: snd_pcm_start() returns -EBADFD (stream raced to RUNNING) -> treated
 * as success, preserving written frame count.
 */
static void test_playback_start_ebadfd_is_benign(void)
{
    MockPcm m = {
        .state = MA_SND_PCM_STATE_SUSPENDED,
        .state_after_recover = MA_SND_PCM_STATE_PREPARED,
        .poll_revents = { POLLERR },
        .poll_ret = { 0 },
        .poll_len = 1,
        .io_ret = { -ESTRPIPE, 128 },
        .io_len = 2,
        .recover_ret = { 0 },
        .recover_len = 1,
        .start_ret = { -EBADFD },
        .start_len = 1,
    };
    Harness h;
    harness_init(&h, &m);

    int16_t frames[128 * 2] = { 0 };
    ma_uint32 written = 0;
    ma_result res = ma_device_write__alsa(&h.dev, frames, 128, &written);
    assert(res == MA_SUCCESS);
    assert(written == 128);
    assert(m.start_calls == 1);
    harness_close(&h);
}

/*
 * Test 1d: back-to-back suspend between writei() and snd_pcm_start():
 * start() returns -ESTRPIPE -> recovers again -> skips wait -> rewrites -> starts.
 */
static void test_playback_start_back_to_back_estrpipe(void)
{
    MockPcm m = {
        .state = MA_SND_PCM_STATE_SUSPENDED,
        .state_after_recover = MA_SND_PCM_STATE_PREPARED,
        .poll_revents = { POLLERR },
        .poll_ret = { 0 },
        .poll_len = 1,
        .io_ret = { -ESTRPIPE, 256, 256 },
        .io_len = 3,
        .recover_ret = { 0, 0 },
        .recover_len = 2,
        .start_ret = { -ESTRPIPE, 0 },
        .start_len = 2,
        .state_after_start = MA_SND_PCM_STATE_RUNNING,
        .change_state_on_start = true,
    };
    Harness h;
    harness_init(&h, &m);

    int16_t frames[256 * 2] = { 0 };
    ma_uint32 written = 0;
    ma_result res = ma_device_write__alsa(&h.dev, frames, 256, &written);
    assert(res == MA_SUCCESS);
    assert(written == 256);
    assert(m.poll_calls == 1);
    assert(m.recover_calls == 2);
    assert(m.start_calls == 2);

    const char *expected[] = {
        "poll_revents", "state", "writei", "recover",
        "writei", "state", "start", "recover",
        "writei", "state", "start"
    };
    assert_events(&m, expected, 11);
    harness_close(&h);
}

/*
 * Test 2: ma_device_wait__alsa() breaks out immediately on POLLERR alone (no
 * POLLOUT / POLLIN) when PCM state is SUSPENDED or XRUN.
 */
static void test_wait_breaks_on_pollerr_without_pollout_for_suspended_and_xrun(void)
{
    const ma_snd_pcm_state_t states[] = {
        MA_SND_PCM_STATE_SUSPENDED,
        MA_SND_PCM_STATE_XRUN,
    };
    for (size_t i = 0; i < sizeof(states) / sizeof(states[0]); i++) {
        MockPcm m = {
            .state = states[i],
            .poll_revents = { POLLERR },
            .poll_ret = { 0 },
            .poll_len = 1,
        };
        Harness h;
        harness_init(&h, &m);

        assert(ma_device_wait_write__alsa(&h.dev) == MA_SUCCESS);
        assert(m.poll_calls == 1);

        m.poll_calls = 0;
        assert(ma_device_wait_read__alsa(&h.dev) == MA_SUCCESS);
        assert(m.poll_calls == 1);

        harness_close(&h);
    }
}

/*
 * Test 3: -EPIPE underrun recovery and -EINTR / -EAGAIN retries in playback.
 */
static void test_playback_epipe_and_eintr_recovery(void)
{
    MockPcm m = {
        .state = MA_SND_PCM_STATE_XRUN,
        .state_after_recover = MA_SND_PCM_STATE_PREPARED,
        .poll_revents = { POLLERR, POLLOUT, POLLOUT },
        .poll_ret = { 0, 0, 0 },
        .poll_len = 3,
        .io_ret = { -EPIPE, -EINTR, -EAGAIN, 256 },
        .io_len = 4,
        .recover_ret = { 0 },
        .recover_len = 1,
        .start_ret = { 0 },
        .start_len = 1,
        .state_after_start = MA_SND_PCM_STATE_RUNNING,
        .change_state_on_start = true,
    };
    Harness h;
    harness_init(&h, &m);

    int16_t frames[256 * 2] = { 0 };
    ma_uint32 written = 0;
    ma_result res = ma_device_write__alsa(&h.dev, frames, 256, &written);
    assert(res == MA_SUCCESS);
    assert(written == 256);
    assert(m.recover_last_err == -EPIPE);
    assert(m.state == MA_SND_PCM_STATE_RUNNING);

    const char *expected[] = {
        "poll_revents", "state", "writei", "recover",
        "writei", /* -EINTR (after skipWait) */
        "poll_revents", "writei", /* -EAGAIN */
        "poll_revents", "writei", "state", "start"
    };
    assert_events(&m, expected, 11);
    harness_close(&h);
}

/*
 * Test 4a: capture path -ESTRPIPE recovery (dmix/prepare fallback -> PREPARED -> start()).
 */
static void test_capture_estrpipe_recover_and_conditional_start(void)
{
    MockPcm m = {
        .state = MA_SND_PCM_STATE_SUSPENDED,
        .state_after_recover = MA_SND_PCM_STATE_PREPARED,
        .poll_revents = { POLLERR, POLLIN, POLLIN },
        .poll_ret = { 0, 0, 0 },
        .poll_len = 3,
        .io_ret = { -ESTRPIPE, -EINTR, 256 },
        .io_len = 3,
        .recover_ret = { 0 },
        .recover_len = 1,
        .start_ret = { 0 },
        .start_len = 1,
        .state_after_start = MA_SND_PCM_STATE_RUNNING,
        .change_state_on_start = true,
    };
    Harness h;
    harness_init(&h, &m);

    int16_t frames[256 * 2] = { 0 };
    ma_uint32 read_frames = 0;
    ma_result res = ma_device_read__alsa(&h.dev, frames, 256, &read_frames);
    assert(res == MA_SUCCESS);
    assert(read_frames == 256);
    assert(m.recover_last_err == -ESTRPIPE);
    assert(m.start_calls == 1);
    assert(m.state == MA_SND_PCM_STATE_RUNNING);

    const char *expected[] = {
        "poll_revents", "state", "readi", "recover", "state", "start",
        "poll_revents", "readi",
        "poll_revents", "readi"
    };
    assert_events(&m, expected, 10);
    harness_close(&h);
}

/*
 * Test 4b: capture path -ESTRPIPE when snd_pcm_recover() resumes directly to
 * RUNNING (INFO_RESUME): snd_pcm_start() must NOT be called.
 */
static void test_capture_estrpipe_already_running_skips_start(void)
{
    MockPcm m = {
        .state = MA_SND_PCM_STATE_SUSPENDED,
        .state_after_recover = MA_SND_PCM_STATE_RUNNING,
        .poll_revents = { POLLERR, POLLIN },
        .poll_ret = { 0, 0 },
        .poll_len = 2,
        .io_ret = { -ESTRPIPE, 128 },
        .io_len = 2,
        .recover_ret = { 0 },
        .recover_len = 1,
        .start_len = 0,
    };
    Harness h;
    harness_init(&h, &m);

    int16_t frames[128 * 2] = { 0 };
    ma_uint32 read_frames = 0;
    ma_result res = ma_device_read__alsa(&h.dev, frames, 128, &read_frames);
    assert(res == MA_SUCCESS);
    assert(read_frames == 128);
    assert(m.start_calls == 0);
    harness_close(&h);
}

/*
 * Test 5: Unrecoverable errors (-ENODEV, DISCONNECTED, POLLNVAL, recover failure)
 * terminate immediately instead of spinning forever.
 */
static void test_unrecoverable_errors_exit_immediately(void)
{
    /* 5a: POLLERR + DISCONNECTED (even with POLLOUT set) -> MA_NO_DEVICE without calling writei. */
    {
        MockPcm m = {
            .state = MA_SND_PCM_STATE_DISCONNECTED,
            .poll_revents = { POLLERR | POLLOUT },
            .poll_ret = { 0 },
            .poll_len = 1,
        };
        Harness h;
        harness_init(&h, &m);

        int16_t frames[64] = { 0 };
        ma_uint32 written = 99;
        assert(ma_device_write__alsa(&h.dev, frames, 32, &written) == MA_NO_DEVICE);
        assert(written == 0);
        assert(m.poll_calls == 1);
        assert(m.io_calls == 0);
        harness_close(&h);
    }

    /* 5b: POLLNVAL in wait -> MA_ERROR immediately. */
    {
        MockPcm m = {
            .state = MA_SND_PCM_STATE_RUNNING,
            .poll_revents = { POLLNVAL },
            .poll_ret = { 0 },
            .poll_len = 1,
        };
        Harness h;
        harness_init(&h, &m);

        assert(ma_device_wait_write__alsa(&h.dev) == MA_ERROR);
        assert(m.poll_calls == 1);
        harness_close(&h);
    }

    /* 5c: writei() returns -ENODEV -> returns ma_result_from_errno(ENODEV) immediately. */
    {
        MockPcm m = {
            .state = MA_SND_PCM_STATE_RUNNING,
            .poll_revents = { POLLOUT },
            .poll_ret = { 0 },
            .poll_len = 1,
            .io_ret = { -ENODEV },
            .io_len = 1,
        };
        Harness h;
        harness_init(&h, &m);

        int16_t frames[64] = { 0 };
        ma_uint32 written = 99;
        assert(ma_device_write__alsa(&h.dev, frames, 32, &written) == MA_DOES_NOT_EXIST);
        assert(written == 0);
        assert(m.io_calls == 1);
        assert(m.recover_calls == 0);
        harness_close(&h);
    }

    /* 5d: readi() returns -ENODEV -> returns ma_result_from_errno(ENODEV) immediately. */
    {
        MockPcm m = {
            .state = MA_SND_PCM_STATE_RUNNING,
            .poll_revents = { POLLIN },
            .poll_ret = { 0 },
            .poll_len = 1,
            .io_ret = { -ENODEV },
            .io_len = 1,
        };
        Harness h;
        harness_init(&h, &m);

        int16_t frames[64] = { 0 };
        ma_uint32 read_frames = 99;
        assert(ma_device_read__alsa(&h.dev, frames, 32, &read_frames) == MA_DOES_NOT_EXIST);
        assert(read_frames == 0);
        assert(m.io_calls == 1);
        assert(m.recover_calls == 0);
        harness_close(&h);
    }

    /* 5e: snd_pcm_recover() fails with -ENODEV after -ESTRPIPE -> propagates error. */
    {
        MockPcm m = {
            .state = MA_SND_PCM_STATE_SUSPENDED,
            .poll_revents = { POLLERR },
            .poll_ret = { 0 },
            .poll_len = 1,
            .io_ret = { -ESTRPIPE },
            .io_len = 1,
            .recover_ret = { -ENODEV },
            .recover_len = 1,
        };
        Harness h;
        harness_init(&h, &m);

        int16_t frames[64] = { 0 };
        ma_uint32 written = 99;
        assert(ma_device_write__alsa(&h.dev, frames, 32, &written) == MA_DOES_NOT_EXIST);
        assert(written == 0);
        assert(m.recover_calls == 1);
        assert(m.start_calls == 0);
        harness_close(&h);
    }
}

/*
 * Test 6: Capture -EPIPE overrun recovery and wakeupfd stop signaling.
 */
static void test_capture_epipe_and_wakeupfd(void)
{
    /* 6a: Capture -EPIPE recovers, starts from PREPARED, then reads. */
    {
        MockPcm m = {
            .state = MA_SND_PCM_STATE_XRUN,
            .state_after_recover = MA_SND_PCM_STATE_PREPARED,
            .poll_revents = { POLLERR, POLLIN },
            .poll_ret = { 0, 0 },
            .poll_len = 2,
            .io_ret = { -EPIPE, 64 },
            .io_len = 2,
            .recover_ret = { 0 },
            .recover_len = 1,
            .start_ret = { 0 },
            .start_len = 1,
            .state_after_start = MA_SND_PCM_STATE_RUNNING,
            .change_state_on_start = true,
        };
        Harness h;
        harness_init(&h, &m);

        int16_t frames[64 * 2] = { 0 };
        ma_uint32 read_frames = 0;
        assert(ma_device_read__alsa(&h.dev, frames, 64, &read_frames) == MA_SUCCESS);
        assert(read_frames == 64);
        assert(m.recover_last_err == -EPIPE);
        assert(m.start_calls == 1);
        harness_close(&h);
    }

    /* 6b: wakeupfd readable -> wait returns MA_DEVICE_NOT_STARTED cleanly. */
    {
        MockPcm m = {
            .state = MA_SND_PCM_STATE_RUNNING,
            .poll_len = 0,
        };
        Harness h;
        harness_init(&h, &m);

        ma_uint64 wake = 1;
        assert(write(h.wakeup_pipe[1], &wake, sizeof(wake)) == (ssize_t)sizeof(wake));
        assert(ma_device_wait_write__alsa(&h.dev) == MA_DEVICE_NOT_STARTED);
        assert(m.poll_calls == 0);
        harness_close(&h);
    }
}

int main(void)
{
    test_playback_estrpipe_dmix_recover_skip_wait_write_start();
    test_playback_estrpipe_already_running_no_extra_start();
    test_playback_start_ebadfd_is_benign();
    test_playback_start_back_to_back_estrpipe();
    test_wait_breaks_on_pollerr_without_pollout_for_suspended_and_xrun();
    test_playback_epipe_and_eintr_recovery();
    test_capture_estrpipe_recover_and_conditional_start();
    test_capture_estrpipe_already_running_skips_start();
    test_unrecoverable_errors_exit_immediately();
    test_capture_epipe_and_wakeupfd();
    puts("miniaudio_alsa_resume_test: ok");
    return 0;
}
