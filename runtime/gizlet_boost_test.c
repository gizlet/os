/* Host unit tests for Gizlet Boost float32 dynamics limiter DSP and LADSPA plugin. */
#include <assert.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "gizlet_boost_dsp.h"
#include "ladspa_abi.h"

#define TEST_PI 3.14159265358979323846
#define TEST_RATE 48000

static double test_sin(double rad) {
    while (rad > TEST_PI) rad -= 2.0 * TEST_PI;
    while (rad < -TEST_PI) rad += 2.0 * TEST_PI;
    double x2 = rad * rad;
    return rad * (1.0 - x2 * (1.0 / 6.0 - x2 * (1.0 / 120.0 - x2 * (1.0 / 5040.0 - x2 / 362880.0))));
}

static double approx_rms(double mean_sq) {
    if (mean_sq <= 0.0) return 0.0;
    double x = mean_sq;
    for (int k = 0; k < 24; k++) x = 0.5 * (x + mean_sq / x);
    return x;
}

static void fill_sine_planar(float *l, float *r, size_t frames, double freq_hz, float amp) {
    for (size_t i = 0; i < frames; i++) {
        double phase = 2.0 * TEST_PI * freq_hz * (double)i / (double)TEST_RATE;
        float s = amp * (float)test_sin(phase);
        l[i] = s;
        r[i] = s;
    }
}

static void test_ladspa_descriptor_metadata(void) {
    const LADSPA_Descriptor *d = ladspa_descriptor(0);
    assert(d != NULL);
    assert(ladspa_descriptor(1) == NULL);
    assert(strcmp(d->Label, "gizlet_boost") == 0);
    assert((d->Properties & LADSPA_PROPERTY_HARD_RT_CAPABLE) != 0);
    assert(d->PortCount == 5);
    assert(strcmp(d->PortNames[0], "gain_db") == 0);
    assert(strcmp(d->PortNames[1], "in_l") == 0);
    assert(strcmp(d->PortNames[2], "in_r") == 0);
    assert(strcmp(d->PortNames[3], "out_l") == 0);
    assert(strcmp(d->PortNames[4], "out_r") == 0);
    assert(d->PortRangeHints[0].LowerBound == -12.0f);
    assert(d->PortRangeHints[0].UpperBound == 12.0f);
    assert((d->PortRangeHints[0].HintDescriptor & LADSPA_HINT_DEFAULT_0) != 0);
}

static void test_zero_db_unity_passthrough_via_ladspa(void) {
    const LADSPA_Descriptor *d = ladspa_descriptor(0);
    LADSPA_Handle h = d->instantiate(d, TEST_RATE);
    assert(h != NULL);

    float in_l[] = {0.0f, 0.001f, -0.001f, 0.5f, -0.5f, 1.0f, -1.0f};
    float in_r[] = {-0.0f, -0.25f, 0.25f, 0.75f, -0.75f, -1.0f, 1.0f};
    enum { N = sizeof(in_l) / sizeof(in_l[0]) };
    float out_l[N] = {0};
    float out_r[N] = {0};
    float gain_db = 0.0f;

    d->connect_port(h, 0, &gain_db);
    d->connect_port(h, 1, in_l);
    d->connect_port(h, 2, in_r);
    d->connect_port(h, 3, out_l);
    d->connect_port(h, 4, out_r);
    d->activate(h);
    d->run(h, N);

    for (size_t i = 0; i < N; i++) {
        assert(memcmp(&out_l[i], &in_l[i], sizeof(float)) == 0);
        assert(memcmp(&out_r[i], &in_r[i], sizeof(float)) == 0);
    }

    /* NaN control value also safely passes through at unity. */
    float nan_gain = 0.0f / 0.0f;
    gain_db = nan_gain;
    memset(out_l, 0, sizeof(out_l));
    memset(out_r, 0, sizeof(out_r));
    d->run(h, N);
    for (size_t i = 0; i < N; i++) {
        assert(memcmp(&out_l[i], &in_l[i], sizeof(float)) == 0);
        assert(memcmp(&out_r[i], &in_r[i], sizeof(float)) == 0);
    }

    d->cleanup(h);
}

static void test_attenuation_and_in_place_aliasing(void) {
    const LADSPA_Descriptor *d = ladspa_descriptor(0);
    LADSPA_Handle h = d->instantiate(d, TEST_RATE);
    assert(h != NULL);

    float buf_l[] = {0.8f, -0.8f, 1.0f, -1.0f};
    float buf_r[] = {0.4f, -0.4f, -1.0f, 1.0f};
    float gain_db = -12.0f;

    d->connect_port(h, 0, &gain_db);
    d->connect_port(h, 1, buf_l);
    d->connect_port(h, 2, buf_r);
    d->connect_port(h, 3, buf_l);
    d->connect_port(h, 4, buf_r);
    d->activate(h);
    d->run(h, 4);

    float expected = GIZLET_BOOST_GAINS[GIZLET_BOOST_MIN_STEP];
    assert(gizlet_boost_fabsf(buf_l[0] - 0.8f * expected) < 1e-6f);
    assert(gizlet_boost_fabsf(buf_l[2] - expected) < 1e-6f);
    assert(gizlet_boost_fabsf(buf_r[3] - expected) < 1e-6f);
    d->cleanup(h);
}

static void test_quiet_signal_linear_full_boost(void) {
    enum { FRAMES = 4800 };
    float *in_l = malloc(FRAMES * sizeof(float));
    float *in_r = malloc(FRAMES * sizeof(float));
    float *out_l = malloc(FRAMES * sizeof(float));
    float *out_r = malloc(FRAMES * sizeof(float));
    assert(in_l && in_r && out_l && out_r);

    fill_sine_planar(in_l, in_r, FRAMES, 1000.0, 0.1f);
    gizlet_boost_state_t state;
    gizlet_boost_state_reset(&state);
    gizlet_boost_process_f32_stereo(
        &state, out_l, out_r, in_l, in_r, FRAMES, 8.0f, TEST_RATE);

    float gain_8 = GIZLET_BOOST_GAINS[100];
    float max_out = 0.0f;
    for (size_t i = 0; i < FRAMES; i++) {
        assert(gizlet_boost_fabsf(out_l[i] - in_l[i] * gain_8) < 1e-5f);
        assert(out_l[i] == out_r[i]);
        float a = gizlet_boost_fabsf(out_l[i]);
        if (a > max_out) max_out = a;
    }
    assert(max_out > 0.250f && max_out < 0.253f);

    /* +12.0 dB full linear gain on quiet signal (0.1 * 3.98107 = 0.3981). */
    gizlet_boost_state_reset(&state);
    gizlet_boost_process_f32_stereo(
        &state, out_l, out_r, in_l, in_r, FRAMES, 12.0f, TEST_RATE);
    float gain_12 = GIZLET_BOOST_GAINS[GIZLET_BOOST_MAX_STEP];
    float max_out_12 = 0.0f;
    for (size_t i = 0; i < FRAMES; i++) {
        assert(gizlet_boost_fabsf(out_l[i] - in_l[i] * gain_12) < 1e-5f);
        assert(out_l[i] == out_r[i]);
        float a = gizlet_boost_fabsf(out_l[i]);
        if (a > max_out_12) max_out_12 = a;
    }
    assert(max_out_12 > 0.397f && max_out_12 < 0.400f);

    /* Over-range input clamps cleanly to +12.0 dB. */
    assert(gizlet_boost_clamp_db(18.0f) == 12.0f);
    assert(gizlet_boost_gain_for_db(18.0f) == gain_12);

    free(in_l);
    free(in_r);
    free(out_l);
    free(out_r);
}

static double measure_sine_db(float amp, double freq_hz, float gain_db, float *peak_out) {
    enum { FRAMES = 9600 };
    float *in_l = malloc(FRAMES * sizeof(float));
    float *in_r = malloc(FRAMES * sizeof(float));
    float *out_l = malloc(FRAMES * sizeof(float));
    float *out_r = malloc(FRAMES * sizeof(float));
    assert(in_l && in_r && out_l && out_r);

    fill_sine_planar(in_l, in_r, FRAMES, freq_hz, amp);
    gizlet_boost_state_t state;
    gizlet_boost_state_reset(&state);
    gizlet_boost_process_f32_stereo(
        &state, out_l, out_r, in_l, in_r, FRAMES, gain_db, TEST_RATE);

    float peak = 0.0f;
    double sum_sq = 0.0;
    for (size_t i = 0; i < FRAMES; i++) {
        assert(out_l[i] == out_r[i]);
        float a = gizlet_boost_fabsf(out_l[i]);
        if (gain_db > 0.0f) {
            assert(a < GIZLET_BOOST_SOFT_MAX);
        }
        if (a > peak) peak = a;
        if (i >= FRAMES / 2) sum_sq += (double)out_l[i] * (double)out_l[i];
    }

    *peak_out = peak;
    free(in_l);
    free(in_r);
    free(out_l);
    free(out_r);
    return sum_sq / (double)(FRAMES - FRAMES / 2);
}

static void test_high_amplitude_sines_never_clip(void) {
    float peak_half = 0.0f;
    double rms_half = approx_rms(measure_sine_db(0.5f, 1000.0, 8.0f, &peak_half));
    assert(peak_half < GIZLET_BOOST_SOFT_MAX);
    assert(rms_half >= 0.70);

    float peak_full = 0.0f;
    double rms_full = approx_rms(measure_sine_db(1.0f, 1000.0, 8.0f, &peak_full));
    assert(peak_full < GIZLET_BOOST_SOFT_MAX);
    assert(rms_full > rms_half);

    /* Bus-level mixed over-unity input (e.g. 2 apps summing to 1.8) stays safely limited. */
    float peak_mixed = 0.0f;
    double rms_mixed = approx_rms(measure_sine_db(1.8f, 1000.0, 8.0f, &peak_mixed));
    assert(peak_mixed < GIZLET_BOOST_SOFT_MAX);
    assert(rms_mixed >= rms_full * 0.95);

    /* +12.0 dB high-amplitude and over-unity bus mixes also stay safely below soft ceiling. */
    float peak_half_12 = 0.0f;
    double rms_half_12 = approx_rms(measure_sine_db(0.5f, 1000.0, 12.0f, &peak_half_12));
    assert(peak_half_12 < GIZLET_BOOST_SOFT_MAX);
    assert(rms_half_12 >= rms_half);

    float peak_mixed_12 = 0.0f;
    double rms_mixed_12 = approx_rms(measure_sine_db(1.8f, 1000.0, 12.0f, &peak_mixed_12));
    assert(peak_mixed_12 < GIZLET_BOOST_SOFT_MAX);
    assert(rms_mixed_12 >= rms_full * 0.95);
}

static void test_monotonic_rms_and_stereo_link(void) {
    double prev_rms = 0.0;
    for (int step = 0; step <= 60; step++) {
        float db = (float)step * 0.2f;
        float peak = 0.0f;
        double rms = approx_rms(measure_sine_db(0.5f, 1000.0, db, &peak));
        assert(rms + 1e-4 >= prev_rms);
        prev_rms = rms;
    }

    /* Stereo peak-linking preserves exact L/R ratio under heavy compression. */
    enum { FRAMES = 256 };
    float in_l[FRAMES], in_r[FRAMES], out_l[FRAMES], out_r[FRAMES];
    for (size_t i = 0; i < FRAMES; i++) {
        in_l[i] = 1.0f;
        in_r[i] = 0.3f;
    }
    gizlet_boost_state_t state;
    gizlet_boost_state_reset(&state);
    gizlet_boost_process_f32_stereo(&state, out_l, out_r, in_l, in_r, FRAMES, 8.0f, TEST_RATE);
    for (size_t i = 0; i < FRAMES; i++) {
        assert(out_l[i] > 0.0f && out_l[i] < GIZLET_BOOST_SOFT_MAX);
        double ratio = (double)out_l[i] / (double)out_r[i];
        assert(ratio > 3.32 && ratio < 3.35);
    }
}

static void test_release_recovery(void) {
    enum { BURST = 2400, SILENCE = 48000 };
    float *burst_l = malloc(BURST * sizeof(float));
    float *burst_r = malloc(BURST * sizeof(float));
    float *sil = calloc(SILENCE, sizeof(float));
    float *tmp_l = malloc(SILENCE * sizeof(float));
    float *tmp_r = malloc(SILENCE * sizeof(float));
    assert(burst_l && burst_r && sil && tmp_l && tmp_r);

    fill_sine_planar(burst_l, burst_r, BURST, 1000.0, 1.0f);
    gizlet_boost_state_t state;
    gizlet_boost_state_reset(&state);
    gizlet_boost_process_f32_stereo(&state, tmp_l, tmp_r, burst_l, burst_r, BURST, 8.0f, TEST_RATE);
    gizlet_boost_process_f32_stereo(&state, tmp_l, tmp_r, sil, sil, SILENCE, 8.0f, TEST_RATE);

    float q_in = 0.1f, q_out_l = 0.0f, q_out_r = 0.0f;
    gizlet_boost_process_f32_stereo(&state, &q_out_l, &q_out_r, &q_in, &q_in, 1, 8.0f, TEST_RATE);
    assert(q_out_l > 0.249f && q_out_l < 0.253f);

    free(burst_l);
    free(burst_r);
    free(sil);
    free(tmp_l);
    free(tmp_r);
}

int main(void) {
    test_ladspa_descriptor_metadata();
    test_zero_db_unity_passthrough_via_ladspa();
    test_attenuation_and_in_place_aliasing();
    test_quiet_signal_linear_full_boost();
    test_high_amplitude_sines_never_clip();
    test_monotonic_rms_and_stereo_link();
    test_release_recovery();
    printf("gizlet_boost_test: all checks passed\n");
    return 0;
}
