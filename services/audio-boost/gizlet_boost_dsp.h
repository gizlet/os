/* Dynamics peak-limiter & soft-knee boost DSP for float32 stereo audio.
 *
 * Shared between the PipeWire filter-chain LADSPA plugin
 * (gizlet_boost_ladspa.c) and host unit tests (gizlet_boost_test.c). Uses only
 * basic single-precision floating point and a compile-time dB lookup table so
 * no libm dependency is required.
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
};

#define GIZLET_BOOST_MIN_DB (-12.0f)
#define GIZLET_BOOST_MAX_DB 12.0f
#define GIZLET_BOOST_STEP_DB 0.2f
#define GIZLET_BOOST_ZERO_EPS 0.005f

#define GIZLET_BOOST_THRESH 1.00f
#define GIZLET_BOOST_CEIL 1.35f
#define GIZLET_BOOST_HEADROOM (GIZLET_BOOST_CEIL - GIZLET_BOOST_THRESH)
#define GIZLET_BOOST_KNEE 0.95f
#define GIZLET_BOOST_SOFT_MAX 0.996f
#define GIZLET_BOOST_SOFT_RANGE (GIZLET_BOOST_SOFT_MAX - GIZLET_BOOST_KNEE)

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
    float env;
} gizlet_boost_state_t;

static inline void gizlet_boost_state_reset(gizlet_boost_state_t *state) {
    state->env = 0.0f;
}

static inline float gizlet_boost_clamp_db(float gain_db) {
    /* NaN fails self-equality; treat NaN safely as 0.0 dB unity pass-through. */
    if (!(gain_db == gain_db)) return 0.0f;
    if (gain_db < GIZLET_BOOST_MIN_DB) return GIZLET_BOOST_MIN_DB;
    if (gain_db > GIZLET_BOOST_MAX_DB) return GIZLET_BOOST_MAX_DB;
    return gain_db;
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

static inline float gizlet_boost_fabsf(float x) {
    return x < 0.0f ? -x : x;
}

/* Processes planar stereo float32 buffers (`in_l`/`in_r` -> `out_l`/`out_r`,
 * safe when output buffers alias input buffers). Channels are peak-linked so
 * stereo balance is preserved under compression and transient limiting.
 */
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
    if (frames == 0) return;

    float clamped = gizlet_boost_clamp_db(gain_db);
    if (clamped > -GIZLET_BOOST_ZERO_EPS && clamped < GIZLET_BOOST_ZERO_EPS) {
        gizlet_boost_state_reset(state);
        if (out_l != in_l) memcpy(out_l, in_l, frames * sizeof(float));
        if (out_r != in_r) memcpy(out_r, in_r, frames * sizeof(float));
        return;
    }

    float target_gain = gizlet_boost_gain_for_db(clamped);
    if (clamped < 0.0f) {
        gizlet_boost_state_reset(state);
        for (size_t i = 0; i < frames; i++) {
            float sl = in_l[i];
            float sr = in_r[i];
            out_l[i] = sl * target_gain;
            out_r[i] = sr * target_gain;
        }
        return;
    }

    unsigned int rate = sample_rate > 0 ? sample_rate : GIZLET_BOOST_DEFAULT_RATE;
    float attack_alpha = 1.0f / (1.0f + 0.0001f * (float)rate);
    float release_coef = 1.0f - 1.0f / (1.0f + 0.150f * (float)rate);
    float env = state->env;

    for (size_t i = 0; i < frames; i++) {
        float sl = in_l[i];
        float sr = in_r[i];
        float al = gizlet_boost_fabsf(sl);
        float ar = gizlet_boost_fabsf(sr);
        float in_peak = al > ar ? al : ar;

        float wanted = target_gain * in_peak;
        if (wanted > env) {
            env += attack_alpha * (wanted - env);
        } else {
            env *= release_coef;
        }

        float g_eff = target_gain;
        if (env > GIZLET_BOOST_THRESH && env > 1e-12f) {
            float d = env - GIZLET_BOOST_THRESH;
            float target_env = GIZLET_BOOST_THRESH +
                (d * GIZLET_BOOST_HEADROOM) / (d + GIZLET_BOOST_HEADROOM);
            g_eff *= target_env / env;
        }

        float peak_v = in_peak * g_eff;
        if (peak_v > GIZLET_BOOST_KNEE && peak_v > 1e-12f) {
            float u = (peak_v - GIZLET_BOOST_KNEE) / GIZLET_BOOST_SOFT_RANGE;
            float shaped = GIZLET_BOOST_KNEE +
                GIZLET_BOOST_SOFT_RANGE * (u / (1.0f + u));
            g_eff *= shaped / peak_v;
        }

        out_l[i] = sl * g_eff;
        out_r[i] = sr * g_eff;
    }

    state->env = env;
}

#endif /* GIZLET_BOOST_DSP_H */
