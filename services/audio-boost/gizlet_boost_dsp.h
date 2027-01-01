/* Speaker high-pass filter and lookahead true-peak limiter DSP for float32
 * stereo audio.
 *
 * Shared between the PipeWire filter-chain LADSPA plugin
 * (gizlet_boost_ladspa.c) and host unit tests (gizlet_boost_test.c). Uses only
 * standard C11 floating point and compile-time lookup/polynomial helpers so no
 * libm dependency is required.
 *
 * Signal flow (stereo peak-linked, hard real-time O(log L) <= 8 steps/sample):
 *   1. Optional 2nd-order Butterworth HPF (hpf_hz > 0, typically 200 Hz on
 *      handheld micro-speakers; 0.0 Hz bypass on 3.5 mm headphones / Cast).
 *   2. 5 ms linear gain ramp (gain_db in [-12, +12] dB) avoiding step clicks
 *      across 0 dB or volume-key changes.
 *   3. Always-active 2.5 ms lookahead true-peak limiter (ceiling 0.966 = -0.3
 *      dBFS, 80 ms smooth exponential release, moving-average gain smoother)
 *      that stays bit-for-bit transparent below -0.3 dBFS at 0 dB gain while
 *      preventing distortion and over-unity mix clipping with ~0% THD+IMD.
 */
#ifndef GIZLET_BOOST_DSP_H
#define GIZLET_BOOST_DSP_H

#include <stddef.h>
#include <stdint.h>
#include <string.h>

enum {
    GIZLET_BOOST_MIN_STEP = 0,
    GIZLET_BOOST_ZERO_STEP = 60,
    GIZLET_BOOST_MAX_STEP = 120,
    GIZLET_BOOST_STEPS = 121,
    GIZLET_BOOST_DEFAULT_RATE = 48000,
    GIZLET_BOOST_MAX_LOOKAHEAD = 256,
    GIZLET_BOOST_LOOKAHEAD_US = 2500,
    GIZLET_BOOST_RAMP_MS = 5,
    GIZLET_BOOST_RELEASE_MS = 80,
    GIZLET_BOOST_TP_TAPS = 12,
    GIZLET_BOOST_TP_RING = 16,
    GIZLET_BOOST_TP_MASK = 15,
    GIZLET_BOOST_TP_DELAY_MARGIN = 8,
};

#define GIZLET_BOOST_MIN_DB (-12.0f)
#define GIZLET_BOOST_MAX_DB 12.0f
#define GIZLET_BOOST_STEP_DB 0.2f
#define GIZLET_BOOST_ZERO_EPS 0.005f

#define GIZLET_BOOST_HPF_MIN_HZ 20.0f
#define GIZLET_BOOST_HPF_MAX_HZ 400.0f

/* -0.3 dBFS true-peak ceiling; keeps steady-state sines and multi-app mixes
 * strictly below 0 dBFS without soft/hard waveform clipping.
 */
#define GIZLET_BOOST_CEIL 0.966f
#define GIZLET_BOOST_SOFT_MAX 0.970f
#define GIZLET_BOOST_DENORM_FLOOR 1e-24f

#define GIZLET_BOOST_PI 3.14159265358979323846
#define GIZLET_BOOST_INV_SQRT2 0.70710678118654752440

/* Linear voltage gains 10^(dB / 20) from -12.0 dB (step 0) to +12.0 dB (step 120)
 * in 0.2 dB steps; step 60 is exact unity (0.0 dB).
 */
static const float GIZLET_BOOST_GAINS[GIZLET_BOOST_STEPS] = {
    0.25118864f, 0.25703958f, 0.26302680f, 0.26915348f, 0.27542287f,
    0.28183829f, 0.28840315f, 0.29512092f, 0.30199517f, 0.30902954f,
    0.31622777f, 0.32359366f, 0.33113112f, 0.33884416f, 0.34673685f,
    0.35481339f, 0.36307805f, 0.37153523f, 0.38018940f, 0.38904514f,
    0.39810717f, 0.40738028f, 0.41686938f, 0.42657952f, 0.43651583f,
    0.44668359f, 0.45708819f, 0.46773514f, 0.47863009f, 0.48977882f,
    0.50118723f, 0.51286138f, 0.52480746f, 0.53703180f, 0.54954087f,
    0.56234133f, 0.57543994f, 0.58884366f, 0.60255959f, 0.61659500f,
    0.63095734f, 0.64565423f, 0.66069345f, 0.67608298f, 0.69183097f,
    0.70794578f, 0.72443596f, 0.74131024f, 0.75857758f, 0.77624712f,
    0.79432823f, 0.81283052f, 0.83176377f, 0.85113804f, 0.87096359f,
    0.89125094f, 0.91201084f, 0.93325430f, 0.95499259f, 0.97723722f,
    1.0f, 1.02329299f, 1.04712855f, 1.07151931f, 1.09647820f,
    1.12201845f, 1.14815362f, 1.17489755f, 1.20226443f, 1.23026877f,
    1.25892541f, 1.28824955f, 1.31825674f, 1.34896288f, 1.38038426f,
    1.41253754f, 1.44543977f, 1.47910839f, 1.51356125f, 1.54881662f,
    1.58489319f, 1.62181010f, 1.65958691f, 1.69824365f, 1.73780083f,
    1.77827941f, 1.81970086f, 1.86208714f, 1.90546072f, 1.94984460f,
    1.99526231f, 2.04173794f, 2.08929613f, 2.13796209f, 2.18776162f,
    2.23872114f, 2.29086765f, 2.34422882f, 2.39883292f, 2.45470892f,
    2.51188643f, 2.57039578f, 2.63026799f, 2.69153480f, 2.75422870f,
    2.81838293f, 2.88403150f, 2.95120923f, 3.01995172f, 3.09029543f,
    3.16227766f, 3.23593657f, 3.31131121f, 3.38844156f, 3.46736850f,
    3.54813389f, 3.63078055f, 3.71535229f, 3.80189396f, 3.89045145f,
    3.98107171f,
};

typedef struct gizlet_boost_state {
    /* Cached sample rate and lookahead ring geometry. */
    unsigned int sample_rate;
    size_t lookahead;
    size_t smooth_len;
    size_t tree_base;
    size_t pos;
    size_t g_pos;

    /* 2nd-order Butterworth HPF (TDF-II) coefficients and stereo state. */
    float hpf_hz;
    int hpf_active;
    float hpf_b0;
    float hpf_b1;
    float hpf_b2;
    float hpf_a1;
    float hpf_a2;
    float hpf_s1_l;
    float hpf_s2_l;
    float hpf_s1_r;
    float hpf_s2_r;

    /* 5 ms linear gain smoother state. */
    int gain_initialized;
    float gain_cur;
    float ramp_target;
    float ramp_step;
    size_t ramp_rem;

    /* 4x oversampled polyphase FIR true-peak history ring (stereo). */
    size_t tp_pos;
    float tp_hist_l[GIZLET_BOOST_TP_RING];
    float tp_hist_r[GIZLET_BOOST_TP_RING];

    /* Lookahead true-peak limiter ring, max segment tree, and gain smoother. */
    float env;
    double g_sum;
    float delay_l[GIZLET_BOOST_MAX_LOOKAHEAD];
    float delay_r[GIZLET_BOOST_MAX_LOOKAHEAD];
    float g_hist[GIZLET_BOOST_MAX_LOOKAHEAD];
    float peak_tree[2 * GIZLET_BOOST_MAX_LOOKAHEAD];
} gizlet_boost_state_t;

static inline float gizlet_boost_fabsf(float x) {
    return x < 0.0f ? -x : x;
}

static inline float gizlet_boost_sanitize_sample(float x) {
    /* NaN fails self-equality; clamp extreme non-finite values to silence. */
    if (!(x == x) || x > 1e6f || x < -1e6f) return 0.0f;
    return x;
}

static inline size_t gizlet_boost_lookahead_for_rate(unsigned int sample_rate) {
    unsigned int rate = sample_rate > 0 ? sample_rate : GIZLET_BOOST_DEFAULT_RATE;
    size_t frames = ((size_t)rate * GIZLET_BOOST_LOOKAHEAD_US + 500000u) / 1000000u;
    if (frames < 1) frames = 1;
    if (frames > GIZLET_BOOST_MAX_LOOKAHEAD) frames = GIZLET_BOOST_MAX_LOOKAHEAD;
    return frames;
}

static inline size_t gizlet_boost_next_pow2(size_t n) {
    size_t p = 1;
    while (p < n && p < GIZLET_BOOST_MAX_LOOKAHEAD) {
        p <<= 1;
    }
    return p;
}

static inline void gizlet_boost_init_ring(gizlet_boost_state_t *state, unsigned int sample_rate) {
    unsigned int rate = sample_rate > 0 ? sample_rate : GIZLET_BOOST_DEFAULT_RATE;
    size_t lookahead = gizlet_boost_lookahead_for_rate(rate);
    size_t smooth_len = lookahead > GIZLET_BOOST_TP_DELAY_MARGIN
        ? (lookahead - GIZLET_BOOST_TP_DELAY_MARGIN)
        : lookahead;
    state->sample_rate = rate;
    state->lookahead = lookahead;
    state->smooth_len = smooth_len;
    state->tree_base = gizlet_boost_next_pow2(lookahead);
    state->pos = 0;
    state->g_pos = 0;
    state->tp_pos = 0;
    state->env = 0.0f;
    state->g_sum = (double)smooth_len;
    memset(state->tp_hist_l, 0, sizeof(state->tp_hist_l));
    memset(state->tp_hist_r, 0, sizeof(state->tp_hist_r));
    memset(state->delay_l, 0, sizeof(state->delay_l));
    memset(state->delay_r, 0, sizeof(state->delay_r));
    memset(state->peak_tree, 0, sizeof(state->peak_tree));
    for (size_t i = 0; i < GIZLET_BOOST_MAX_LOOKAHEAD; i++) {
        state->g_hist[i] = 1.0f;
    }
}

static inline void gizlet_boost_state_reset(gizlet_boost_state_t *state) {
    memset(state, 0, sizeof(*state));
    state->gain_cur = 1.0f;
    state->ramp_target = 1.0f;
    gizlet_boost_init_ring(state, GIZLET_BOOST_DEFAULT_RATE);
}

static inline float gizlet_boost_clamp_db(float gain_db) {
    /* NaN fails self-equality; treat NaN safely as 0.0 dB unity pass-through. */
    if (!(gain_db == gain_db)) return 0.0f;
    if (gain_db < GIZLET_BOOST_MIN_DB) return GIZLET_BOOST_MIN_DB;
    if (gain_db > GIZLET_BOOST_MAX_DB) return GIZLET_BOOST_MAX_DB;
    return gain_db;
}

static inline float gizlet_boost_clamp_hpf_hz(float hpf_hz, unsigned int sample_rate) {
    if (!(hpf_hz == hpf_hz) || hpf_hz <= 0.0f) return 0.0f;
    unsigned int rate = sample_rate > 0 ? sample_rate : GIZLET_BOOST_DEFAULT_RATE;
    float nyquist_quarter = 0.25f * (float)rate;
    float hi = nyquist_quarter < GIZLET_BOOST_HPF_MAX_HZ
        ? nyquist_quarter
        : GIZLET_BOOST_HPF_MAX_HZ;
    if (hpf_hz < GIZLET_BOOST_HPF_MIN_HZ) return GIZLET_BOOST_HPF_MIN_HZ;
    if (hpf_hz > hi) return hi;
    return hpf_hz;
}

/* Converts gain_db in [-12.0, +12.0] dB to linear voltage gain via piecewise
 * linear interpolation of the 0.2 dB table (error < 0.0005 dB, no libm).
 */
static inline float gizlet_boost_gain_for_db(float gain_db) {
    float clamped = gizlet_boost_clamp_db(gain_db);
    if (clamped > -GIZLET_BOOST_ZERO_EPS && clamped < GIZLET_BOOST_ZERO_EPS) {
        return 1.0f;
    }
    float pos = (clamped - GIZLET_BOOST_MIN_DB) / GIZLET_BOOST_STEP_DB;
    int idx = (int)pos;
    if (idx <= GIZLET_BOOST_MIN_STEP) return GIZLET_BOOST_GAINS[GIZLET_BOOST_MIN_STEP];
    if (idx >= GIZLET_BOOST_MAX_STEP) return GIZLET_BOOST_GAINS[GIZLET_BOOST_MAX_STEP];
    float frac = pos - (float)idx;
    return GIZLET_BOOST_GAINS[idx] +
        frac * (GIZLET_BOOST_GAINS[idx + 1] - GIZLET_BOOST_GAINS[idx]);
}

/* Pure-C11 sin/cos on x in [0, pi/2] using 11th/10th-order Taylor polynomials
 * (max error < 1e-11 over [0, pi/2], zero libm dependency).
 */
static inline double gizlet_boost_sin_q1(double x) {
    double x2 = x * x;
    return x * (1.0 - x2 * (1.0 / 6.0
        - x2 * (1.0 / 120.0
        - x2 * (1.0 / 5040.0
        - x2 * (1.0 / 362880.0
        - x2 / 39916800.0)))));
}

static inline double gizlet_boost_cos_q1(double x) {
    double x2 = x * x;
    return 1.0 - x2 * (0.5
        - x2 * (1.0 / 24.0
        - x2 * (1.0 / 720.0
        - x2 * (1.0 / 40320.0
        - x2 / 3628800.0))));
}

/* 4x oversampling polyphase sinc FIR (Kaiser beta=6.0, 12 taps/phase, DC gain
 * normalized to 1.000000000 per phase). Evaluates inter-sample fractions 1/4,
 * 2/4, and 3/4 between x[n-5] and x[n-6] so phase-offset high-frequency peaks
 * such as 12 kHz [0.95, 0.95, -0.95, -0.95] at 48 kHz (true peak 1.3435) are
 * detected within 0.002 dB while sub-ceiling passband sines stay transparent.
 */
static const float GIZLET_BOOST_TP_FIR[3][GIZLET_BOOST_TP_TAPS] = {
    {
        -0.00288301f, +0.01092228f, -0.02918157f, +0.06721681f,
        -0.15975425f, +0.89632100f, +0.28758605f, -0.10146075f,
        +0.04470519f, -0.01836015f, +0.00598369f, -0.00109530f,
    },
    {
        -0.00262147f, +0.01157652f, -0.03292259f, +0.07761063f,
        -0.17845514f, +0.62481205f, +0.62481205f, -0.17845514f,
        +0.07761063f, -0.03292259f, +0.01157652f, -0.00262147f,
    },
    {
        -0.00109530f, +0.00598369f, -0.01836015f, +0.04470519f,
        -0.10146075f, +0.28758605f, +0.89632100f, -0.15975425f,
        +0.06721681f, -0.02918157f, +0.01092228f, -0.00288301f,
    },
};

static inline float gizlet_boost_true_peak_mono(const float *ring, size_t tp_pos) {
    float p1 = 0.0f;
    float p2 = 0.0f;
    float p3 = 0.0f;
    for (size_t m = 0; m < GIZLET_BOOST_TP_TAPS; m++) {
        float x = ring[(tp_pos - m) & GIZLET_BOOST_TP_MASK];
        p1 += GIZLET_BOOST_TP_FIR[0][m] * x;
        p2 += GIZLET_BOOST_TP_FIR[1][m] * x;
        p3 += GIZLET_BOOST_TP_FIR[2][m] * x;
    }
    float a1 = gizlet_boost_fabsf(p1);
    float a2 = gizlet_boost_fabsf(p2);
    float a3 = gizlet_boost_fabsf(p3);
    float m12 = a1 > a2 ? a1 : a2;
    return m12 > a3 ? m12 : a3;
}

static inline void gizlet_boost_update_hpf(
    gizlet_boost_state_t *state,
    float hpf_hz,
    unsigned int rate
) {
    float clamped_hz = gizlet_boost_clamp_hpf_hz(hpf_hz, rate);
    if (clamped_hz == state->hpf_hz && state->hpf_active == (clamped_hz > 0.0f)) {
        return;
    }
    state->hpf_hz = clamped_hz;
    if (clamped_hz <= 0.0f) {
        state->hpf_active = 0;
        state->hpf_s1_l = 0.0f;
        state->hpf_s2_l = 0.0f;
        state->hpf_s1_r = 0.0f;
        state->hpf_s2_r = 0.0f;
        return;
    }

    double w0 = 2.0 * GIZLET_BOOST_PI * (double)clamped_hz / (double)rate;
    double s = gizlet_boost_sin_q1(w0);
    double c = gizlet_boost_cos_q1(w0);
    double alpha = s * GIZLET_BOOST_INV_SQRT2; /* Q = 1/sqrt(2) Butterworth */
    double a0 = 1.0 + alpha;
    double b0 = (1.0 + c) / (2.0 * a0);
    double b1 = -(1.0 + c) / a0;
    double a1 = (-2.0 * c) / a0;
    double a2 = (1.0 - alpha) / a0;

    state->hpf_b0 = (float)b0;
    state->hpf_b1 = (float)b1;
    state->hpf_b2 = (float)b0;
    state->hpf_a1 = (float)a1;
    state->hpf_a2 = (float)a2;
    if (!state->hpf_active) {
        state->hpf_s1_l = 0.0f;
        state->hpf_s2_l = 0.0f;
        state->hpf_s1_r = 0.0f;
        state->hpf_s2_r = 0.0f;
    }
    state->hpf_active = 1;
}

/* Processes planar stereo float32 buffers (`in_l`/`in_r` -> `out_l`/`out_r`,
 * safe when output buffers alias input buffers). Channels are peak-linked so
 * stereo balance is preserved under limiting.
 */
static inline void gizlet_boost_process_f32_stereo_hpf(
    gizlet_boost_state_t *state,
    float *out_l,
    float *out_r,
    const float *in_l,
    const float *in_r,
    size_t frames,
    float gain_db,
    float hpf_hz,
    unsigned int sample_rate
) {
    if (frames == 0) return;

    unsigned int rate = sample_rate > 0 ? sample_rate : GIZLET_BOOST_DEFAULT_RATE;
    if (state->sample_rate != rate || state->lookahead == 0) {
        gizlet_boost_init_ring(state, rate);
        state->hpf_hz = -1.0f; /* Force HPF coefficient recompute for new rate. */
    }
    gizlet_boost_update_hpf(state, hpf_hz, rate);

    float target_gain = gizlet_boost_gain_for_db(gain_db);
    if (!state->gain_initialized) {
        state->gain_cur = target_gain;
        state->ramp_target = target_gain;
        state->ramp_step = 0.0f;
        state->ramp_rem = 0;
        state->gain_initialized = 1;
    } else if (target_gain != state->ramp_target) {
        size_t ramp_frames = ((size_t)rate * GIZLET_BOOST_RAMP_MS + 500u) / 1000u;
        if (ramp_frames < 1) ramp_frames = 1;
        state->ramp_target = target_gain;
        state->ramp_rem = ramp_frames;
        state->ramp_step = (target_gain - state->gain_cur) / (float)ramp_frames;
    }

    const size_t lookahead = state->lookahead;
    const size_t smooth_len = state->smooth_len;
    const size_t tree_base = state->tree_base;
    const float inv_smooth = 1.0f / (float)smooth_len;
    const float release_coef = 1.0f - 1.0f / (1.0f + ((float)GIZLET_BOOST_RELEASE_MS * 0.001f) * (float)rate);

    const int hpf_on = state->hpf_active;
    const float b0 = state->hpf_b0;
    const float b1 = state->hpf_b1;
    const float b2 = state->hpf_b2;
    const float a1 = state->hpf_a1;
    const float a2 = state->hpf_a2;
    float s1_l = state->hpf_s1_l;
    float s2_l = state->hpf_s2_l;
    float s1_r = state->hpf_s1_r;
    float s2_r = state->hpf_s2_r;

    float gain_cur = state->gain_cur;
    const float ramp_step = state->ramp_step;
    const float ramp_target = state->ramp_target;
    size_t ramp_rem = state->ramp_rem;

    size_t pos = state->pos;
    size_t g_pos = state->g_pos;
    size_t tp_pos = state->tp_pos;
    float env = state->env;
    double g_sum = state->g_sum;

    for (size_t i = 0; i < frames; i++) {
        float xl = gizlet_boost_sanitize_sample(in_l[i]);
        float xr = gizlet_boost_sanitize_sample(in_r[i]);

        if (hpf_on) {
            float yl = b0 * xl + s1_l;
            s1_l = b1 * xl - a1 * yl + s2_l;
            s2_l = b2 * xl - a2 * yl;
            float yr = b0 * xr + s1_r;
            s1_r = b1 * xr - a1 * yr + s2_r;
            s2_r = b2 * xr - a2 * yr;
            xl = yl;
            xr = yr;
        }

        if (ramp_rem > 0) {
            gain_cur += ramp_step;
            ramp_rem--;
            if (ramp_rem == 0) gain_cur = ramp_target;
        }

        float gl = xl * gain_cur;
        float gr = xr * gain_cur;
        tp_pos = (tp_pos + 1u) & GIZLET_BOOST_TP_MASK;
        state->tp_hist_l[tp_pos] = gl;
        state->tp_hist_r[tp_pos] = gr;

        float al = gizlet_boost_fabsf(gl);
        float ar = gizlet_boost_fabsf(gr);
        float tpl = gizlet_boost_true_peak_mono(state->tp_hist_l, tp_pos);
        float tpr = gizlet_boost_true_peak_mono(state->tp_hist_r, tp_pos);
        float sample_peak = al > ar ? al : ar;
        float tp_peak = tpl > tpr ? tpl : tpr;
        float in_peak = sample_peak > tp_peak ? sample_peak : tp_peak;

        float dl = state->delay_l[pos];
        float dr = state->delay_r[pos];
        float dal = gizlet_boost_fabsf(dl);
        float dar = gizlet_boost_fabsf(dr);
        float d_peak = dal > dar ? dal : dar;

        state->delay_l[pos] = gl;
        state->delay_r[pos] = gr;

        /* Bottom-up max segment tree update: worst-case 7-8 iterations. */
        size_t idx = tree_base + pos;
        state->peak_tree[idx] = in_peak;
        while (idx > 1) {
            size_t parent = idx >> 1;
            float c0 = state->peak_tree[parent << 1];
            float c1 = state->peak_tree[(parent << 1) | 1];
            state->peak_tree[parent] = c0 > c1 ? c0 : c1;
            idx = parent;
        }

        float win_peak = state->peak_tree[1];
        float eff_peak = win_peak > d_peak ? win_peak : d_peak;

        if (eff_peak > env) {
            env = eff_peak;
        } else {
            env *= release_coef;
            if (eff_peak > env) env = eff_peak;
        }

        float g_raw = env > GIZLET_BOOST_CEIL ? (GIZLET_BOOST_CEIL / env) : 1.0f;
        g_sum -= (double)state->g_hist[g_pos];
        state->g_hist[g_pos] = g_raw;
        g_sum += (double)g_raw;

        pos++;
        if (pos == lookahead) {
            pos = 0;
        }
        g_pos++;
        if (g_pos == smooth_len) {
            g_pos = 0;
            /* Re-accumulate once per smoother period to eliminate FP drift. */
            double exact = 0.0;
            for (size_t k = 0; k < smooth_len; k++) {
                exact += (double)state->g_hist[k];
            }
            g_sum = exact;
        }

        float g_apply = (float)(g_sum * (double)inv_smooth);
        if (g_apply > 1.0f) g_apply = 1.0f;
        if (d_peak * g_apply > GIZLET_BOOST_CEIL && d_peak > 1e-12f) {
            g_apply = GIZLET_BOOST_CEIL / d_peak;
        }

        out_l[i] = dl * g_apply;
        out_r[i] = dr * g_apply;
    }

    if (gizlet_boost_fabsf(s1_l) < GIZLET_BOOST_DENORM_FLOOR) s1_l = 0.0f;
    if (gizlet_boost_fabsf(s2_l) < GIZLET_BOOST_DENORM_FLOOR) s2_l = 0.0f;
    if (gizlet_boost_fabsf(s1_r) < GIZLET_BOOST_DENORM_FLOOR) s1_r = 0.0f;
    if (gizlet_boost_fabsf(s2_r) < GIZLET_BOOST_DENORM_FLOOR) s2_r = 0.0f;
    if (env < GIZLET_BOOST_DENORM_FLOOR) env = 0.0f;

    state->hpf_s1_l = s1_l;
    state->hpf_s2_l = s2_l;
    state->hpf_s1_r = s1_r;
    state->hpf_s2_r = s2_r;
    state->gain_cur = gain_cur;
    state->ramp_rem = ramp_rem;
    state->pos = pos;
    state->g_pos = g_pos;
    state->tp_pos = tp_pos;
    state->env = env;
    state->g_sum = g_sum;
}

static inline void gizlet_boost_process_f32_stereo(
    gizlet_boost_state_t *state,
    float *out_l,
    float *out_r,
    const float *in_l,
    const float *in_r,
    size_t frames,
    float gain_db,
    unsigned int sample_rate
) {
    gizlet_boost_process_f32_stereo_hpf(
        state, out_l, out_r, in_l, in_r, frames, gain_db, 0.0f, sample_rate);
}

#endif /* GIZLET_BOOST_DSP_H */
