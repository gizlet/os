/* Host unit tests for Gizlet Boost v2 HPF + lookahead true-peak limiter DSP
 * and LADSPA v1.1 plugin.
 */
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

static double test_cos(double rad) {
    return test_sin(rad + 0.5 * TEST_PI);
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
    assert(d->PortCount == 6);
    assert(strcmp(d->PortNames[0], "gain_db") == 0);
    assert(strcmp(d->PortNames[1], "in_l") == 0);
    assert(strcmp(d->PortNames[2], "in_r") == 0);
    assert(strcmp(d->PortNames[3], "out_l") == 0);
    assert(strcmp(d->PortNames[4], "out_r") == 0);
    assert(strcmp(d->PortNames[5], "hpf_hz") == 0);
    assert(d->PortRangeHints[0].LowerBound == -12.0f);
    assert(d->PortRangeHints[0].UpperBound == 12.0f);
    assert((d->PortRangeHints[0].HintDescriptor & LADSPA_HINT_DEFAULT_0) != 0);
    assert(d->PortRangeHints[5].LowerBound == 0.0f);
    assert(d->PortRangeHints[5].UpperBound == 400.0f);
    assert((d->PortRangeHints[5].HintDescriptor & LADSPA_HINT_DEFAULT_0) != 0);
}

static void test_zero_db_transparent_and_over_unity_safe_via_ladspa(void) {
    const LADSPA_Descriptor *d = ladspa_descriptor(0);
    LADSPA_Handle h = d->instantiate(d, TEST_RATE);
    assert(h != NULL);

    const size_t lookahead = gizlet_boost_lookahead_for_rate(TEST_RATE);
    assert(lookahead == 120);

    const float pat_l[] = {0.0f, 0.001f, -0.001f, 0.25f, -0.25f, 0.5f, -0.5f};
    const float pat_r[] = {0.0f, -0.25f, 0.25f, 0.5f, -0.5f, -0.5f, 0.5f};
    enum { PAT_N = sizeof(pat_l) / sizeof(pat_l[0]) };
    const size_t total = lookahead + PAT_N;

    float *in_l = calloc(total, sizeof(float));
    float *in_r = calloc(total, sizeof(float));
    float *out_l = calloc(total, sizeof(float));
    float *out_r = calloc(total, sizeof(float));
    assert(in_l && in_r && out_l && out_r);

    memcpy(in_l, pat_l, sizeof(pat_l));
    memcpy(in_r, pat_r, sizeof(pat_r));
    float gain_db = 0.0f;
    float hpf_hz = 0.0f;

    d->connect_port(h, 0, &gain_db);
    d->connect_port(h, 1, in_l);
    d->connect_port(h, 2, in_r);
    d->connect_port(h, 3, out_l);
    d->connect_port(h, 4, out_r);
    d->connect_port(h, 5, &hpf_hz);
    d->activate(h);
    d->run(h, total);

    /* Below -0.3 dBFS at 0 dB gain passes through bit-exact after lookahead. */
    for (size_t i = 0; i < PAT_N; i++) {
        assert(gizlet_boost_fabsf(out_l[lookahead + i] - pat_l[i]) < 1e-6f);
        assert(gizlet_boost_fabsf(out_r[lookahead + i] - pat_r[i]) < 1e-6f);
    }

    /* NaN control values also stay safe at unity / HPF bypass. */
    float nan_val = 0.0f / 0.0f;
    gain_db = nan_val;
    hpf_hz = nan_val;
    d->activate(h);
    d->run(h, total);
    for (size_t i = 0; i < PAT_N; i++) {
        assert(gizlet_boost_fabsf(out_l[lookahead + i] - pat_l[i]) < 1e-6f);
        assert(gizlet_boost_fabsf(out_r[lookahead + i] - pat_r[i]) < 1e-6f);
    }

    /* At 0 dB gain, an over-unity multi-app mix (1.8) is STILL limited <= CEIL. */
    gain_db = 0.0f;
    hpf_hz = 0.0f;
    d->activate(h);
    for (size_t i = 0; i < total; i++) {
        in_l[i] = 1.8f;
        in_r[i] = -1.8f;
    }
    d->run(h, total);
    for (size_t i = 0; i < total; i++) {
        assert(gizlet_boost_fabsf(out_l[i]) <= GIZLET_BOOST_CEIL + 1e-5f);
        assert(gizlet_boost_fabsf(out_r[i]) <= GIZLET_BOOST_CEIL + 1e-5f);
    }
    /* A 0 -> 1.8 step has ~1.18x bandlimited Gibbs inter-sample overshoot at
     * the leading edge, so the 4x true-peak detector pulls the initial 2.6 ms
     * down to ~0.82 before releasing toward CEIL over the 80 ms release window.
     */
    assert(out_l[total - 1] > 0.78f);

    free(in_l);
    free(in_r);
    free(out_l);
    free(out_r);
    d->cleanup(h);
}

static void test_attenuation_and_in_place_aliasing(void) {
    const LADSPA_Descriptor *d = ladspa_descriptor(0);
    LADSPA_Handle h = d->instantiate(d, TEST_RATE);
    assert(h != NULL);

    const size_t lookahead = gizlet_boost_lookahead_for_rate(TEST_RATE);
    const size_t total = lookahead + 4;
    float *buf_l = calloc(total, sizeof(float));
    float *buf_r = calloc(total, sizeof(float));
    assert(buf_l && buf_r);

    buf_l[0] = 0.8f;
    buf_l[1] = -0.8f;
    buf_l[2] = 1.0f;
    buf_l[3] = -1.0f;
    buf_r[0] = 0.4f;
    buf_r[1] = -0.4f;
    buf_r[2] = -1.0f;
    buf_r[3] = 1.0f;

    float gain_db = -12.0f;
    float hpf_hz = 0.0f;

    d->connect_port(h, 0, &gain_db);
    d->connect_port(h, 1, buf_l);
    d->connect_port(h, 2, buf_r);
    d->connect_port(h, 3, buf_l);
    d->connect_port(h, 4, buf_r);
    d->connect_port(h, 5, &hpf_hz);
    d->activate(h);
    d->run(h, total);

    float expected = GIZLET_BOOST_GAINS[GIZLET_BOOST_MIN_STEP];
    assert(gizlet_boost_fabsf(buf_l[lookahead + 0] - 0.8f * expected) < 1e-6f);
    assert(gizlet_boost_fabsf(buf_l[lookahead + 2] - expected) < 1e-6f);
    assert(gizlet_boost_fabsf(buf_r[lookahead + 3] - expected) < 1e-6f);

    free(buf_l);
    free(buf_r);
    d->cleanup(h);
}

static void test_quiet_signal_linear_full_boost(void) {
    enum { FRAMES = 4800 };
    const size_t lookahead = gizlet_boost_lookahead_for_rate(TEST_RATE);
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
    for (size_t i = lookahead; i < FRAMES; i++) {
        assert(gizlet_boost_fabsf(out_l[i] - in_l[i - lookahead] * gain_8) < 1e-5f);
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
    for (size_t i = lookahead; i < FRAMES; i++) {
        assert(gizlet_boost_fabsf(out_l[i] - in_l[i - lookahead] * gain_12) < 1e-5f);
        assert(out_l[i] == out_r[i]);
        float a = gizlet_boost_fabsf(out_l[i]);
        if (a > max_out_12) max_out_12 = a;
    }
    assert(max_out_12 > 0.397f && max_out_12 < 0.400f);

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
        assert(a <= GIZLET_BOOST_CEIL + 1e-5f);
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

static void test_high_amplitude_sines_and_transients_never_clip(void) {
    float peak_half = 0.0f;
    double rms_half = approx_rms(measure_sine_db(0.5f, 1000.0, 8.0f, &peak_half));
    assert(peak_half <= GIZLET_BOOST_CEIL + 1e-5f);
    assert(rms_half > 0.67 && rms_half < 0.70);

    float peak_full = 0.0f;
    double rms_full = approx_rms(measure_sine_db(1.0f, 1000.0, 8.0f, &peak_full));
    assert(peak_full <= GIZLET_BOOST_CEIL + 1e-5f);
    assert(rms_full > 0.67 && rms_full < 0.70);

    /* Bus-level mixed over-unity input (1.8) stays strictly <= CEIL. */
    float peak_mixed = 0.0f;
    double rms_mixed = approx_rms(measure_sine_db(1.8f, 1000.0, 12.0f, &peak_mixed));
    assert(peak_mixed <= GIZLET_BOOST_CEIL + 1e-5f);
    assert(rms_mixed > 0.67 && rms_mixed < 0.70);

    /* Sudden step transient 0 -> 1.8 at +12 dB produces zero overshoot. */
    enum { N = 1500 };
    float in_l[N], in_r[N], out_l[N], out_r[N];
    for (size_t i = 0; i < N; i++) {
        float v = (i >= 500 && i < 1000) ? 1.8f : 0.0f;
        in_l[i] = v;
        in_r[i] = v;
    }
    gizlet_boost_state_t state;
    gizlet_boost_state_reset(&state);
    gizlet_boost_process_f32_stereo(&state, out_l, out_r, in_l, in_r, N, 12.0f, TEST_RATE);
    float max_step_peak = 0.0f;
    for (size_t i = 0; i < N; i++) {
        float a = gizlet_boost_fabsf(out_l[i]);
        assert(a <= GIZLET_BOOST_CEIL + 1e-5f);
        if (a > max_step_peak) max_step_peak = a;
    }
    /* Bandlimited 4x true-peak limiting catches the ~1.18x Gibbs overshoot at
     * the 0 -> 1.8 step edge and releases smoothly across the 10 ms pulse.
     */
    assert(max_step_peak > 0.80f);
}

static void test_two_tone_thd_imd_clean(void) {
    /* Standard 250 Hz + 1 kHz two-tone test (-0.9 dBFS combined peak).
     * Verifies lookahead true-peak limiting achieves < 0.2% THD+IMD across
     * +4, +6, +8, and +12 dB boost (v1 wave-shaping produced 8.7%..11.9%).
     */
    enum { FRAMES = 19200, ANALYZE_N = 4800, ANALYZE_START = 9600 };
    float *in_l = malloc(FRAMES * sizeof(float));
    float *in_r = malloc(FRAMES * sizeof(float));
    float *out_l = malloc(FRAMES * sizeof(float));
    float *out_r = malloc(FRAMES * sizeof(float));
    assert(in_l && in_r && out_l && out_r);

    for (size_t i = 0; i < FRAMES; i++) {
        double p1 = 2.0 * TEST_PI * 250.0 * (double)i / (double)TEST_RATE;
        double p2 = 2.0 * TEST_PI * 1000.0 * (double)i / (double)TEST_RATE;
        float s = 0.45f * (float)test_sin(p1) + 0.45f * (float)test_sin(p2);
        in_l[i] = s;
        in_r[i] = s;
    }

    const float gains[] = {0.0f, 4.0f, 6.0f, 8.0f, 12.0f};
    for (size_t gi = 0; gi < sizeof(gains) / sizeof(gains[0]); gi++) {
        gizlet_boost_state_t state;
        gizlet_boost_state_reset(&state);
        gizlet_boost_process_f32_stereo(
            &state, out_l, out_r, in_l, in_r, FRAMES, gains[gi], TEST_RATE);

        double p_tot = 0.0;
        double re1 = 0.0, im1 = 0.0, re2 = 0.0, im2 = 0.0;
        for (size_t i = 0; i < ANALYZE_N; i++) {
            double x = (double)out_l[ANALYZE_START + i];
            p_tot += x * x;
            double a1 = 2.0 * TEST_PI * 250.0 * (double)i / (double)TEST_RATE;
            double a2 = 2.0 * TEST_PI * 1000.0 * (double)i / (double)TEST_RATE;
            re1 += x * test_cos(a1);
            im1 += x * test_sin(a1);
            re2 += x * test_cos(a2);
            im2 += x * test_sin(a2);
        }
        p_tot /= (double)ANALYZE_N;
        double scale = 2.0 / (double)ANALYZE_N;
        double p_sig = 0.5 * ((re1 * scale) * (re1 * scale) + (im1 * scale) * (im1 * scale))
                     + 0.5 * ((re2 * scale) * (re2 * scale) + (im2 * scale) * (im2 * scale));
        double p_dist = p_tot > p_sig ? (p_tot - p_sig) : 0.0;
        double thd_ratio = approx_rms(p_dist / p_sig);
        assert(thd_ratio < 0.002); /* < 0.2% THD+IMD */
    }

    free(in_l);
    free(in_r);
    free(out_l);
    free(out_r);
}

static void test_butterworth_hpf_response(void) {
    /* Verify 200 Hz 2nd-order Butterworth HPF attenuation curve:
     *   60 Hz:  ~ -21 dB  (gain ~ 0.089)
     *   100 Hz: ~ -12.3 dB (gain ~ 0.242)
     *   200 Hz: ~ -3.01 dB (gain ~ 0.707)
     *   1000 Hz: ~ 0.0 dB  (gain ~ 0.999)
     */
    enum { FRAMES = 19200 };
    float *in_l = malloc(FRAMES * sizeof(float));
    float *in_r = malloc(FRAMES * sizeof(float));
    float *out_l = malloc(FRAMES * sizeof(float));
    float *out_r = malloc(FRAMES * sizeof(float));
    assert(in_l && in_r && out_l && out_r);

    const struct {
        double freq;
        double min_gain;
        double max_gain;
    } cases[] = {
        {60.0,   0.075, 0.105},
        {100.0,  0.220, 0.265},
        {200.0,  0.680, 0.735},
        {1000.0, 0.985, 1.010},
    };

    for (size_t ci = 0; ci < sizeof(cases) / sizeof(cases[0]); ci++) {
        fill_sine_planar(in_l, in_r, FRAMES, cases[ci].freq, 0.5f);
        gizlet_boost_state_t state;
        gizlet_boost_state_reset(&state);
        gizlet_boost_process_f32_stereo_hpf(
            &state, out_l, out_r, in_l, in_r, FRAMES, 0.0f, 200.0f, TEST_RATE);

        double in_sq = 0.0, out_sq = 0.0;
        for (size_t i = FRAMES / 2; i < FRAMES; i++) {
            in_sq += (double)in_l[i] * (double)in_l[i];
            out_sq += (double)out_l[i] * (double)out_l[i];
        }
        double ratio = approx_rms(out_sq / in_sq);
        assert(ratio >= cases[ci].min_gain && ratio <= cases[ci].max_gain);
    }

    /* HPF = 0 Hz bypass leaves 60 Hz completely untouched. */
    fill_sine_planar(in_l, in_r, FRAMES, 60.0, 0.5f);
    gizlet_boost_state_t state;
    gizlet_boost_state_reset(&state);
    gizlet_boost_process_f32_stereo_hpf(
        &state, out_l, out_r, in_l, in_r, FRAMES, 0.0f, 0.0f, TEST_RATE);
    double in_sq = 0.0, out_sq = 0.0;
    for (size_t i = FRAMES / 2; i < FRAMES; i++) {
        in_sq += (double)in_l[i] * (double)in_l[i];
        out_sq += (double)out_l[i] * (double)out_l[i];
    }
    double bypass_ratio = approx_rms(out_sq / in_sq);
    assert(bypass_ratio > 0.999 && bypass_ratio < 1.001);

    free(in_l);
    free(in_r);
    free(out_l);
    free(out_r);
}

static void test_gain_ramp_no_step_click(void) {
    /* Stepping gain_db from 0 dB -> +8 dB -> 0 dB on a constant DC 0.2 signal
     * ramps smoothly over 5 ms (240 samples @ 48 kHz) with no abrupt jump.
     */
    enum { SEG = 512 };
    float in_l[SEG], in_r[SEG], out_l[SEG], out_r[SEG];
    for (size_t i = 0; i < SEG; i++) {
        in_l[i] = 0.2f;
        in_r[i] = 0.2f;
    }

    gizlet_boost_state_t state;
    gizlet_boost_state_reset(&state);
    /* Prime delay line at 0 dB. */
    gizlet_boost_process_f32_stereo(&state, out_l, out_r, in_l, in_r, SEG, 0.0f, TEST_RATE);
    float prev = out_l[SEG - 1];
    assert(gizlet_boost_fabsf(prev - 0.2f) < 1e-5f);

    /* Ramp up to +8 dB: max delta per sample <= (0.2 * (2.512 - 1.0)) / 240 ~= 0.00126. */
    gizlet_boost_process_f32_stereo(&state, out_l, out_r, in_l, in_r, SEG, 8.0f, TEST_RATE);
    for (size_t i = 0; i < SEG; i++) {
        assert(gizlet_boost_fabsf(out_l[i] - prev) < 0.003f);
        prev = out_l[i];
    }
    assert(gizlet_boost_fabsf(out_l[SEG - 1] - 0.2f * GIZLET_BOOST_GAINS[100]) < 1e-4f);

    /* Ramp back down to 0 dB smoothly. */
    gizlet_boost_process_f32_stereo(&state, out_l, out_r, in_l, in_r, SEG, 0.0f, TEST_RATE);
    for (size_t i = 0; i < SEG; i++) {
        assert(gizlet_boost_fabsf(out_l[i] - prev) < 0.003f);
        prev = out_l[i];
    }
    assert(gizlet_boost_fabsf(out_l[SEG - 1] - 0.2f) < 1e-4f);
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

    /* Stereo peak-linking preserves exact L/R ratio under heavy limiting. */
    enum { FRAMES = 512 };
    const size_t lookahead = gizlet_boost_lookahead_for_rate(TEST_RATE);
    float in_l[FRAMES], in_r[FRAMES], out_l[FRAMES], out_r[FRAMES];
    for (size_t i = 0; i < FRAMES; i++) {
        in_l[i] = 1.0f;
        in_r[i] = 0.3f;
    }
    gizlet_boost_state_t state;
    gizlet_boost_state_reset(&state);
    gizlet_boost_process_f32_stereo(&state, out_l, out_r, in_l, in_r, FRAMES, 8.0f, TEST_RATE);
    for (size_t i = lookahead; i < FRAMES; i++) {
        assert(out_l[i] > 0.0f && out_l[i] <= GIZLET_BOOST_CEIL + 1e-5f);
        double ratio = (double)out_l[i] / (double)out_r[i];
        assert(ratio > 3.32 && ratio < 3.35);
    }
}

static void test_release_recovery(void) {
    enum { BURST = 2400, SILENCE = 48000, PROBE = 256 };
    const size_t lookahead = gizlet_boost_lookahead_for_rate(TEST_RATE);
    float *burst_l = malloc(BURST * sizeof(float));
    float *burst_r = malloc(BURST * sizeof(float));
    float *sil = calloc(SILENCE, sizeof(float));
    float *tmp_l = malloc(SILENCE * sizeof(float));
    float *tmp_r = malloc(SILENCE * sizeof(float));
    float probe_in[PROBE], probe_out_l[PROBE], probe_out_r[PROBE];
    assert(burst_l && burst_r && sil && tmp_l && tmp_r);

    fill_sine_planar(burst_l, burst_r, BURST, 1000.0, 1.0f);
    for (size_t i = 0; i < PROBE; i++) probe_in[i] = 0.1f;

    gizlet_boost_state_t state;
    gizlet_boost_state_reset(&state);
    gizlet_boost_process_f32_stereo(&state, tmp_l, tmp_r, burst_l, burst_r, BURST, 8.0f, TEST_RATE);
    gizlet_boost_process_f32_stereo(&state, tmp_l, tmp_r, sil, sil, SILENCE, 8.0f, TEST_RATE);
    gizlet_boost_process_f32_stereo(
        &state, probe_out_l, probe_out_r, probe_in, probe_in, PROBE, 8.0f, TEST_RATE);
    assert(probe_out_l[lookahead] > 0.249f && probe_out_l[lookahead] < 0.253f);

    free(burst_l);
    free(burst_r);
    free(sil);
    free(tmp_l);
    free(tmp_r);
}

static void test_inter_sample_true_peak_limiting(void) {
    /* 12 kHz sine at 48 kHz sampled at 45 deg phase offset:
     *   [+0.95, +0.95, -0.95, -0.95, ...]
     * Every raw sample is 0.95 (< 0.966 ceiling), yet the continuous-time
     * reconstructed peak is 0.95 * sqrt(2) ~= 1.3435 (+2.56 dBFS).
     * The 4x oversampled true-peak detector must catch it and attenuate the
     * output so its reconstructed 4x true peak stays <= GIZLET_BOOST_CEIL.
     */
    enum { FRAMES = 2048 };
    float in_l[FRAMES], in_r[FRAMES], out_l[FRAMES], out_r[FRAMES];
    for (size_t i = 0; i < FRAMES; i++) {
        float s = (i % 4u) < 2u ? 0.95f : -0.95f;
        in_l[i] = s;
        in_r[i] = -s;
    }

    gizlet_boost_state_t state;
    gizlet_boost_state_reset(&state);
    gizlet_boost_process_f32_stereo(
        &state, out_l, out_r, in_l, in_r, FRAMES, 0.0f, TEST_RATE);

    /* Measure reconstructed 4x true peak of the steady-state output. */
    float ring_l[GIZLET_BOOST_TP_RING] = {0};
    float ring_r[GIZLET_BOOST_TP_RING] = {0};
    size_t tp_pos = 0;
    float max_sample = 0.0f;
    float max_tp = 0.0f;
    for (size_t i = 0; i < FRAMES; i++) {
        tp_pos = (tp_pos + 1u) & GIZLET_BOOST_TP_MASK;
        ring_l[tp_pos] = out_l[i];
        ring_r[tp_pos] = out_r[i];
        if (i >= 512) {
            float sl = gizlet_boost_fabsf(out_l[i]);
            float sr = gizlet_boost_fabsf(out_r[i]);
            float tpl = gizlet_boost_true_peak_mono(ring_l, tp_pos);
            float tpr = gizlet_boost_true_peak_mono(ring_r, tp_pos);
            if (sl > max_sample) max_sample = sl;
            if (sr > max_sample) max_sample = sr;
            if (tpl > max_tp) max_tp = tpl;
            if (tpr > max_tp) max_tp = tpr;
        }
    }
    /* Reconstructed true peak must stay strictly below -0.3 dBFS ceiling, and
     * sample amplitude must be pulled down near 0.966 / sqrt(2) ~= 0.683.
     */
    assert(max_tp <= GIZLET_BOOST_CEIL + 1e-3f);
    assert(max_tp >= 0.955f);
    assert(max_sample > 0.675f && max_sample < 0.695f);

    /* Isolated 4-sample burst [0.95, 0.95, -0.95, -0.95] surrounded by silence:
     * because the gain smoother accounts for the 6-sample FIR detector delay,
     * even the very first attack transient stays <= GIZLET_BOOST_CEIL.
     */
    memset(in_l, 0, sizeof(in_l));
    memset(in_r, 0, sizeof(in_r));
    in_l[256] = 0.95f;
    in_l[257] = 0.95f;
    in_l[258] = -0.95f;
    in_l[259] = -0.95f;
    in_r[256] = -0.95f;
    in_r[257] = -0.95f;
    in_r[258] = 0.95f;
    in_r[259] = 0.95f;
    gizlet_boost_state_reset(&state);
    gizlet_boost_process_f32_stereo(
        &state, out_l, out_r, in_l, in_r, 640, 0.0f, TEST_RATE);
    memset(ring_l, 0, sizeof(ring_l));
    memset(ring_r, 0, sizeof(ring_r));
    tp_pos = 0;
    float burst_tp = 0.0f;
    for (size_t i = 0; i < 640; i++) {
        tp_pos = (tp_pos + 1u) & GIZLET_BOOST_TP_MASK;
        ring_l[tp_pos] = out_l[i];
        ring_r[tp_pos] = out_r[i];
        float tpl = gizlet_boost_true_peak_mono(ring_l, tp_pos);
        float tpr = gizlet_boost_true_peak_mono(ring_r, tp_pos);
        float sl = gizlet_boost_fabsf(out_l[i]);
        float sr = gizlet_boost_fabsf(out_r[i]);
        if (tpl > burst_tp) burst_tp = tpl;
        if (tpr > burst_tp) burst_tp = tpr;
        if (sl > burst_tp) burst_tp = sl;
        if (sr > burst_tp) burst_tp = sr;
    }
    assert(burst_tp <= GIZLET_BOOST_CEIL + 1e-3f);
    assert(burst_tp > 0.85f);

    /* Meanwhile, a smooth 1 kHz sine at 0.90 (true peak 0.90 < 0.966) still
     * passes through bit-exact at 0 dB gain.
     */
    const size_t lookahead = gizlet_boost_lookahead_for_rate(TEST_RATE);
    fill_sine_planar(in_l, in_r, FRAMES, 1000.0, 0.90f);
    gizlet_boost_state_reset(&state);
    gizlet_boost_process_f32_stereo(
        &state, out_l, out_r, in_l, in_r, FRAMES, 0.0f, TEST_RATE);
    for (size_t i = lookahead; i < FRAMES; i++) {
        assert(gizlet_boost_fabsf(out_l[i] - in_l[i - lookahead]) < 1e-5f);
    }
}

int main(void) {
    test_ladspa_descriptor_metadata();
    test_zero_db_transparent_and_over_unity_safe_via_ladspa();
    test_attenuation_and_in_place_aliasing();
    test_quiet_signal_linear_full_boost();
    test_high_amplitude_sines_and_transients_never_clip();
    test_two_tone_thd_imd_clean();
    test_butterworth_hpf_response();
    test_gain_ramp_no_step_click();
    test_monotonic_rms_and_stereo_link();
    test_release_recovery();
    test_inter_sample_true_peak_limiting();
    printf("gizlet_boost_test: all checks passed\n");
    return 0;
}
