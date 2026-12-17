/* Dynamics peak-limiter & soft-knee boost DSP for S16_LE PCM audio.
 *
 * Shared between the ALSA extplug plugin (gizlet_boost_pcm.c) and host unit
 * tests (gizlet_boost_test.c). Uses only basic single-precision floating point
 * and a compile-time dB lookup table so no libm dependency is required.
 */
#ifndef GIZLET_BOOST_DSP_H
#define GIZLET_BOOST_DSP_H

#include <stddef.h>
#include <stdint.h>
#include <string.h>

enum {
    GIZLET_BOOST_MIN_STEP = 0,
    GIZLET_BOOST_ZERO_STEP = 60,
    GIZLET_BOOST_MAX_STEP = 100,
    GIZLET_BOOST_STEPS = 101,
    GIZLET_BOOST_MIN_DB_CENTI = -1200,
    GIZLET_BOOST_STEP_DB_CENTI = 20,
    GIZLET_BOOST_DEFAULT_RATE = 44100,
};

#define GIZLET_BOOST_THRESH 0.78f
#define GIZLET_BOOST_CEIL 0.92f
#define GIZLET_BOOST_HEADROOM (GIZLET_BOOST_CEIL - GIZLET_BOOST_THRESH)
#define GIZLET_BOOST_KNEE GIZLET_BOOST_CEIL
#define GIZLET_BOOST_SOFT_MAX 0.985f
#define GIZLET_BOOST_SOFT_RANGE (GIZLET_BOOST_SOFT_MAX - GIZLET_BOOST_KNEE)

/* Linear voltage gains 10^(dB / 20) from -12.0 dB (step 0) to +8.0 dB (step 100)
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
    2.51188643f,
};

typedef struct gizlet_boost_state {
    float env;
} gizlet_boost_state_t;

static inline void gizlet_boost_state_reset(gizlet_boost_state_t *state) {
    state->env = 0.0f;
}

static inline int gizlet_boost_clamp_step(long step) {
    if (step < GIZLET_BOOST_MIN_STEP) return GIZLET_BOOST_MIN_STEP;
    if (step > GIZLET_BOOST_MAX_STEP) return GIZLET_BOOST_MAX_STEP;
    return (int)step;
}

static inline int16_t gizlet_read_s16le(const uint8_t *p) {
#if defined(__BYTE_ORDER__) && __BYTE_ORDER__ == __ORDER_BIG_ENDIAN__
    uint16_t u = (uint16_t)p[0] | ((uint16_t)p[1] << 8);
    return (int16_t)u;
#else
    int16_t s;
    memcpy(&s, p, sizeof(s));
    return s;
#endif
}

static inline void gizlet_write_s16le(uint8_t *p, int16_t s) {
#if defined(__BYTE_ORDER__) && __BYTE_ORDER__ == __ORDER_BIG_ENDIAN__
    uint16_t u = (uint16_t)s;
    p[0] = (uint8_t)(u & 0xffu);
    p[1] = (uint8_t)(u >> 8);
#else
    memcpy(p, &s, sizeof(s));
#endif
}

static inline int16_t gizlet_round_s16(float scaled) {
    int rounded = (int)(scaled >= 0.0f ? (scaled + 0.5f) : (scaled - 0.5f));
    if (rounded > 32767) return 32767;
    if (rounded < -32768) return -32768;
    return (int16_t)rounded;
}

/* Processes `frames` across arbitrary ALSA channel strides (byte step per
 * frame in dst_steps[c] / src_steps[c]). Channels are peak-linked so stereo
 * balance is preserved under compression and transient limiting.
 */
static inline void gizlet_boost_process_strided(
    gizlet_boost_state_t *state,
    uint8_t *const *dst_ptrs,
    const size_t *dst_steps,
    const uint8_t *const *src_ptrs,
    const size_t *src_steps,
    size_t frames,
    size_t channels,
    long gain_step,
    unsigned int sample_rate
) {
    if (frames == 0 || channels == 0) return;

    int step = gizlet_boost_clamp_step(gain_step);
    if (step == GIZLET_BOOST_ZERO_STEP) {
        gizlet_boost_state_reset(state);
        for (size_t i = 0; i < frames; i++) {
            for (size_t c = 0; c < channels; c++) {
                int16_t sample = gizlet_read_s16le(src_ptrs[c] + i * src_steps[c]);
                gizlet_write_s16le(dst_ptrs[c] + i * dst_steps[c], sample);
            }
        }
        return;
    }

    float target_gain = GIZLET_BOOST_GAINS[step];
    if (step < GIZLET_BOOST_ZERO_STEP) {
        gizlet_boost_state_reset(state);
        for (size_t i = 0; i < frames; i++) {
            for (size_t c = 0; c < channels; c++) {
                int16_t sample = gizlet_read_s16le(src_ptrs[c] + i * src_steps[c]);
                gizlet_write_s16le(dst_ptrs[c] + i * dst_steps[c],
                                   gizlet_round_s16((float)sample * target_gain));
            }
        }
        return;
    }

    unsigned int rate = sample_rate > 0 ? sample_rate : GIZLET_BOOST_DEFAULT_RATE;
    float attack_alpha = 1.0f / (1.0f + 0.0001f * (float)rate);
    float release_coef = 1.0f - 1.0f / (1.0f + 0.150f * (float)rate);
    float env = state->env;
    const float inv_32768 = 1.0f / 32768.0f;

    for (size_t i = 0; i < frames; i++) {
        float in_peak = 0.0f;
        for (size_t c = 0; c < channels; c++) {
            int16_t s = gizlet_read_s16le(src_ptrs[c] + i * src_steps[c]);
            float a = (float)s * inv_32768;
            if (a < 0.0f) a = -a;
            if (a > in_peak) in_peak = a;
        }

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

        for (size_t c = 0; c < channels; c++) {
            int16_t s = gizlet_read_s16le(src_ptrs[c] + i * src_steps[c]);
            gizlet_write_s16le(dst_ptrs[c] + i * dst_steps[c],
                               gizlet_round_s16((float)s * g_eff));
        }
    }

    state->env = env;
}

static inline void gizlet_boost_process_interleaved(
    gizlet_boost_state_t *state,
    int16_t *dst,
    const int16_t *src,
    size_t frames,
    size_t channels,
    long gain_step,
    unsigned int sample_rate
) {
    if (frames == 0 || channels == 0) return;
    if (channels == 2) {
        size_t stride = 4;
        uint8_t *dst_ptrs[2] = {(uint8_t *)dst, (uint8_t *)dst + 2};
        const uint8_t *src_ptrs[2] = {(const uint8_t *)src, (const uint8_t *)src + 2};
        size_t steps[2] = {stride, stride};
        gizlet_boost_process_strided(
            state, dst_ptrs, steps, src_ptrs, steps, frames, 2, gain_step, sample_rate);
        return;
    }
    if (channels == 1) {
        size_t stride = 2;
        uint8_t *dst_ptrs[1] = {(uint8_t *)dst};
        const uint8_t *src_ptrs[1] = {(const uint8_t *)src};
        size_t steps[1] = {stride};
        gizlet_boost_process_strided(
            state, dst_ptrs, steps, src_ptrs, steps, frames, 1, gain_step, sample_rate);
        return;
    }

    /* Fall back cleanly for higher channel counts without stack VLA. */
    size_t step_bytes = channels * sizeof(int16_t);
    for (size_t c = 0; c < channels; c++) {
        /* Handled per-frame below only if > 2 channels. */
        (void)c;
    }
    if (gizlet_boost_clamp_step(gain_step) == GIZLET_BOOST_ZERO_STEP) {
        gizlet_boost_state_reset(state);
        if (dst != src) memcpy(dst, src, frames * step_bytes);
        return;
    }
    enum { MAX_STACK_CH = 16 };
    uint8_t *dst_ptrs[MAX_STACK_CH];
    const uint8_t *src_ptrs[MAX_STACK_CH];
    size_t steps[MAX_STACK_CH];
    size_t count = channels > MAX_STACK_CH ? MAX_STACK_CH : channels;
    for (size_t c = 0; c < count; c++) {
        dst_ptrs[c] = (uint8_t *)dst + c * sizeof(int16_t);
        src_ptrs[c] = (const uint8_t *)src + c * sizeof(int16_t);
        steps[c] = step_bytes;
    }
    gizlet_boost_process_strided(
        state, dst_ptrs, steps, src_ptrs, steps, frames, count, gain_step, sample_rate);
}

#endif /* GIZLET_BOOST_DSP_H */
