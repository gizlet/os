/* Host unit tests for Gizlet Boost S16_LE dynamics limiter DSP. */
#include <assert.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>

#include "gizlet_boost_dsp.h"

#define TEST_PI 3.14159265358979323846
#define TEST_RATE 44100

static double test_sin(double rad) {
    while (rad > TEST_PI) rad -= 2.0 * TEST_PI;
    while (rad < -TEST_PI) rad += 2.0 * TEST_PI;
    double x2 = rad * rad;
    return rad * (1.0 - x2 * (1.0 / 6.0 - x2 * (1.0 / 120.0 - x2 * (1.0 / 5040.0 - x2 / 362880.0))));
}

static int abs_i(int v) {
    return v < 0 ? -v : v;
}

static void fill_sine_stereo(int16_t *buf, size_t frames, double freq_hz, int amp) {
    for (size_t i = 0; i < frames; i++) {
        double phase = 2.0 * TEST_PI * freq_hz * (double)i / (double)TEST_RATE;
        double v = (double)amp * test_sin(phase);
        int16_t s = gizlet_round_s16((float)v);
        buf[2 * i] = s;
        buf[2 * i + 1] = s;
    }
}

static void test_zero_db_unity_passthrough(void) {
    static const int16_t edge[] = {
        0, 1, -1, 42, -42, 3276, -3276, 16384, -16384, 32767, -32768, 32767,
    };
    enum { FRAMES = sizeof(edge) / (2 * sizeof(int16_t)) };
    int16_t out[FRAMES * 2];
    gizlet_boost_state_t state;
    gizlet_boost_state_reset(&state);
    state.env = 1.5f;

    gizlet_boost_process_interleaved(
        &state, out, edge, FRAMES, 2, GIZLET_BOOST_ZERO_STEP, TEST_RATE);
    for (size_t i = 0; i < FRAMES * 2; i++) {
        assert(out[i] == edge[i]);
    }
    assert(state.env == 0.0f);
}

static void test_attenuation_step(void) {
    int16_t src[4] = {20000, -20000, 32767, -32768};
    int16_t out[4];
    gizlet_boost_state_t state;
    gizlet_boost_state_reset(&state);

    gizlet_boost_process_interleaved(
        &state, out, src, 2, 2, GIZLET_BOOST_MIN_STEP, TEST_RATE);
    assert(out[0] == 5024);
    assert(out[1] == -5024);
    assert(out[2] == 8231);
    assert(out[3] == -8231);
}

static void test_quiet_signal_linear_full_boost(void) {
    enum { FRAMES = 4410 }; /* 100 ms */
    int16_t *src = malloc(FRAMES * 2 * sizeof(int16_t));
    int16_t *out = malloc(FRAMES * 2 * sizeof(int16_t));
    assert(src && out);

    fill_sine_stereo(src, FRAMES, 1000.0, 3276); /* -20 dBFS */
    gizlet_boost_state_t state;
    gizlet_boost_state_reset(&state);
    gizlet_boost_process_interleaved(
        &state, out, src, FRAMES, 2, GIZLET_BOOST_MAX_STEP, TEST_RATE);

    int max_out = 0;
    for (size_t i = 0; i < FRAMES * 2; i++) {
        int expected = (int)gizlet_round_s16((float)src[i] * GIZLET_BOOST_GAINS[GIZLET_BOOST_MAX_STEP]);
        assert(abs_i((int)out[i] - expected) <= 1);
        int a = abs_i((int)out[i]);
        if (a > max_out) max_out = a;
    }
    assert(max_out >= 8220 && max_out <= 8235);

    free(src);
    free(out);
}

static double measure_sine_step(int amp, double freq_hz, long step, int *overall_peak_out) {
    enum { FRAMES = 8820 }; /* 200 ms */
    int16_t *src = malloc(FRAMES * 2 * sizeof(int16_t));
    int16_t *out = malloc(FRAMES * 2 * sizeof(int16_t));
    assert(src && out);

    fill_sine_stereo(src, FRAMES, freq_hz, amp);
    gizlet_boost_state_t state;
    gizlet_boost_state_reset(&state);
    gizlet_boost_process_interleaved(
        &state, out, src, FRAMES, 2, step, TEST_RATE);

    int overall_peak = 0;
    double sum_sq = 0.0;
    for (size_t i = 0; i < FRAMES; i++) {
        int l = (int)out[2 * i];
        int r = (int)out[2 * i + 1];
        assert(l == r);
        int a = abs_i(l);
        if (step > GIZLET_BOOST_ZERO_STEP) {
            /* Never saturate or flat-top at S16 rails (+/-32767, -32768). */
            assert(a < 32767);
        }
        if (a > overall_peak) overall_peak = a;
        if (i >= FRAMES / 2) sum_sq += (double)l * (double)l;
    }

    *overall_peak_out = overall_peak;
    free(src);
    free(out);
    return sum_sq / (double)(FRAMES - FRAMES / 2);
}

static double approx_rms(double mean_sq) {
    if (mean_sq <= 0.0) return 0.0;
    double x = mean_sq;
    for (int k = 0; k < 24; k++) x = 0.5 * (x + mean_sq / x);
    return x;
}

static void test_high_amplitude_sines_never_clip(void) {
    int peak_half_1k = 0;
    double rms_half_1k = approx_rms(
        measure_sine_step(16384, 1000.0, GIZLET_BOOST_MAX_STEP, &peak_half_1k));
    assert(peak_half_1k < 32640);
    /* Substantially louder than unboosted -6 dBFS (11585 RMS) without hard clipping. */
    assert(rms_half_1k >= 23000.0);

    int peak_full_1k = 0;
    double rms_full_1k = approx_rms(
        measure_sine_step(32767, 1000.0, GIZLET_BOOST_MAX_STEP, &peak_full_1k));
    assert(peak_full_1k < 32640);
    assert(rms_full_1k > rms_half_1k);

    int peak_full_100 = 0;
    double rms_full_100 = approx_rms(
        measure_sine_step(32767, 100.0, GIZLET_BOOST_MAX_STEP, &peak_full_100));
    assert(peak_full_100 < 32640);
    assert(rms_full_100 >= 23500.0);
}

static void test_monotonic_rms_across_boost_steps(void) {
    static const int amps[] = {3276, 16384, 32767};
    static const double freqs[] = {100.0, 1000.0};
    for (size_t fi = 0; fi < sizeof(freqs) / sizeof(freqs[0]); fi++) {
        for (size_t ai = 0; ai < sizeof(amps) / sizeof(amps[0]); ai++) {
            double prev_rms = 0.0;
            for (long step = GIZLET_BOOST_ZERO_STEP; step <= GIZLET_BOOST_MAX_STEP; step++) {
                int peak = 0;
                double rms = approx_rms(measure_sine_step(amps[ai], freqs[fi], step, &peak));
                assert(rms + 2.0 >= prev_rms);
                prev_rms = rms;
            }
        }
    }
}

static void test_instant_transients_and_release_recovery(void) {
    const int16_t probes[] = {16000, 25000, 32767};
    int16_t outs[3] = {0, 0, 0};
    for (size_t i = 0; i < 3; i++) {
        int16_t in[2] = {probes[i], probes[i]};
        int16_t out[2] = {0, 0};
        gizlet_boost_state_t state;
        gizlet_boost_state_reset(&state);
        gizlet_boost_process_interleaved(
            &state, out, in, 1, 2, GIZLET_BOOST_MAX_STEP, TEST_RATE);
        assert(out[0] > 0 && out[0] < 32767);
        outs[i] = out[0];
    }
    /* Soft-knee stays strictly monotonic up to full-scale input. */
    assert(outs[0] < outs[1] && outs[1] < outs[2]);

    /* Negative full-scale -32768 must also stay strictly > -32767. */
    int16_t neg_in[2] = {-32768, -32768};
    int16_t neg_out[2] = {0, 0};
    gizlet_boost_state_t state;
    gizlet_boost_state_reset(&state);
    gizlet_boost_process_interleaved(
        &state, neg_out, neg_in, 1, 2, GIZLET_BOOST_MAX_STEP, TEST_RATE);
    assert(neg_out[0] > -32767 && neg_out[0] < 0);

    /* Charge limiter on full-scale burst, then check 1.0s silence release recovery. */
    enum { BURST = 2205, SILENCE = 44100 };
    int16_t *burst = malloc(BURST * 2 * sizeof(int16_t));
    int16_t *silence = calloc(SILENCE * 2, sizeof(int16_t));
    int16_t *scratch = malloc(SILENCE * 2 * sizeof(int16_t));
    assert(burst && silence && scratch);

    fill_sine_stereo(burst, BURST, 1000.0, 32767);
    gizlet_boost_state_reset(&state);
    gizlet_boost_process_interleaved(
        &state, scratch, burst, BURST, 2, GIZLET_BOOST_MAX_STEP, TEST_RATE);
    gizlet_boost_process_interleaved(
        &state, scratch, silence, SILENCE, 2, GIZLET_BOOST_MAX_STEP, TEST_RATE);

    int16_t quiet_in[2] = {3276, 3276};
    int16_t quiet_out[2] = {0, 0};
    gizlet_boost_process_interleaved(
        &state, quiet_out, quiet_in, 1, 2, GIZLET_BOOST_MAX_STEP, TEST_RATE);
    assert(quiet_out[0] >= 8150 && quiet_out[0] <= 8235);

    free(burst);
    free(silence);
    free(scratch);
}

static void test_stereo_link_and_strided_planar(void) {
    enum { FRAMES = 256 };
    int16_t src[FRAMES * 2];
    int16_t dst[FRAMES * 2];
    for (size_t i = 0; i < FRAMES; i++) {
        src[2 * i] = 32767;
        src[2 * i + 1] = 10000;
    }

    gizlet_boost_state_t interleaved_state;
    gizlet_boost_state_reset(&interleaved_state);
    gizlet_boost_process_interleaved(
        &interleaved_state, dst, src, FRAMES, 2, GIZLET_BOOST_MAX_STEP, TEST_RATE);

    for (size_t i = 0; i < FRAMES; i++) {
        assert(dst[2 * i] > 0 && dst[2 * i] < 32767);
        double expected_ratio = 32767.0 / 10000.0;
        double actual_ratio = (double)dst[2 * i] / (double)dst[2 * i + 1];
        double rel_err = actual_ratio > expected_ratio
            ? (actual_ratio - expected_ratio) / expected_ratio
            : (expected_ratio - actual_ratio) / expected_ratio;
        assert(rel_err < 0.005);
    }

    /* Non-interleaved strided planar processing matches interleaved frame-for-frame. */
    int16_t p_src_l[FRAMES], p_src_r[FRAMES], p_dst_l[FRAMES], p_dst_r[FRAMES];
    for (size_t i = 0; i < FRAMES; i++) {
        p_src_l[i] = src[2 * i];
        p_src_r[i] = src[2 * i + 1];
    }
    uint8_t *dst_ptrs[2] = {(uint8_t *)p_dst_l, (uint8_t *)p_dst_r};
    const uint8_t *src_ptrs[2] = {(const uint8_t *)p_src_l, (const uint8_t *)p_src_r};
    size_t steps[2] = {sizeof(int16_t), sizeof(int16_t)};
    gizlet_boost_state_t planar_state;
    gizlet_boost_state_reset(&planar_state);
    gizlet_boost_process_strided(
        &planar_state, dst_ptrs, steps, src_ptrs, steps, FRAMES, 2, GIZLET_BOOST_MAX_STEP, TEST_RATE);

    for (size_t i = 0; i < FRAMES; i++) {
        assert(p_dst_l[i] == dst[2 * i]);
        assert(p_dst_r[i] == dst[2 * i + 1]);
    }
}

int main(void) {
    test_zero_db_unity_passthrough();
    test_attenuation_step();
    test_quiet_signal_linear_full_boost();
    test_high_amplitude_sines_never_clip();
    test_monotonic_rms_across_boost_steps();
    test_instant_transients_and_release_recovery();
    test_stereo_link_and_strided_planar();
    printf("gizlet_boost_test: all checks passed\n");
    return 0;
}
