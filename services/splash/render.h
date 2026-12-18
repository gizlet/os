/* Drawing the boot splash into a 0xRRGGBB canvas and copying it to the
 * framebuffer in its own pixel format. Everything is pure geometry: a
 * precomputed three-lobe midnight aurora backdrop with 4x4 Bayer dithering,
 * the g_ brand mark as signed distances of its strokes (viewBox 19 9 28 26)
 * with pen-tip spark and diagonal specular sheen, a crisp SDF geometric
 * "G I Z L E T  O S" wordmark, and a hairline luminous progress capsule.
 * Pure functions, tested on the computer running Bazel (render_test.c). */
#ifndef GIZLET_SPLASH_RENDER_H
#define GIZLET_SPLASH_RENDER_H

#include <math.h>
#include <stdbool.h>
#include <stdint.h>
#include <string.h>

#include "timeline.h"

#define RGB_BLACK 0x000000u
#define RGB_BASE_TOP 0x0a0e19u
#define RGB_BASE_MID 0x090b12u
#define RGB_BASE_BOT 0x06080eu
#define RGB_SUN 0xffd23au
#define RGB_SHEEN 0xfffcecu
#define RGB_COBALT 0x2b56ffu
#define RGB_CYAN 0x22c4ffu
#define RGB_WHITE 0xffffffu
#define RGB_WORD 0x9aa6c2u
#define RGB_STATUS 0xc8d4ecu
#define RGB_TRACK 0x1b2030u
#define RGB_TIP 0xfffae0u

/* A half-open rectangle of pixels. */
struct rect {
    int x0, y0, x1, y1;
};

static inline bool rect_empty(struct rect r) { return r.x0 >= r.x1 || r.y0 >= r.y1; }
static inline struct rect rect_clip(struct rect a, struct rect b) {
    struct rect r = {a.x0 > b.x0 ? a.x0 : b.x0, a.y0 > b.y0 ? a.y0 : b.y0,
                     a.x1 < b.x1 ? a.x1 : b.x1, a.y1 < b.y1 ? a.y1 : b.y1};
    if (rect_empty(r))
        r.x1 = r.x0, r.y1 = r.y0;
    return r;
}
static inline long rect_area(struct rect r) { return rect_empty(r) ? 0 : (long)(r.x1 - r.x0) * (r.y1 - r.y0); }

/* W by H pixels of 0x00RRGGBB, W per row. */
struct canvas {
    uint32_t *px;
    int w, h;
};

static inline struct rect canvas_rect(const struct canvas *c) {
    struct rect r = {0, 0, c->w, c->h};
    return r;
}

/* ---- Framebuffer pixel formats ---- */

/* From fb_var_screeninfo: bytes per pixel and each channel's bit offset and length. */
struct pixfmt {
    int bytes;
    int r_off, r_len, g_off, g_len, b_off, b_len;
};

static inline bool pixfmt_valid(const struct pixfmt *f) {
    if (f->bytes < 2 || f->bytes > 4)
        return false;
    const int off[3] = {f->r_off, f->g_off, f->b_off}, len[3] = {f->r_len, f->g_len, f->b_len};
    for (int i = 0; i < 3; i++) {
        if (len[i] < 1 || len[i] > 8 || off[i] < 0 || off[i] + len[i] > f->bytes * 8)
            return false;
    }
    return true;
}

static inline uint32_t pixfmt_pack(const struct pixfmt *f, uint32_t rgb) {
    uint32_t r = (rgb >> 16) & 0xff, g = (rgb >> 8) & 0xff, b = rgb & 0xff;
    return (r >> (8 - f->r_len)) << f->r_off | (g >> (8 - f->g_len)) << f->g_off | (b >> (8 - f->b_len)) << f->b_off;
}

/* Copies R of the canvas to a framebuffer FB_W by FB_H pixels, STRIDE bytes a
 * row, in format F. Whatever lies outside either is left alone. */
static inline void blit(const struct pixfmt *f, const struct canvas *c, struct rect r, uint8_t *fb, int fb_w,
                        int fb_h, long stride) {
    struct rect bounds = {0, 0, fb_w, fb_h};
    r = rect_clip(rect_clip(r, canvas_rect(c)), bounds);
    for (int y = r.y0; y < r.y1; y++) {
        const uint32_t *src = c->px + (long)y * c->w + r.x0;
        uint8_t *dst = fb + (long)y * stride + (long)r.x0 * f->bytes;
        for (int x = r.x0; x < r.x1; x++, dst += f->bytes) {
            uint32_t v = pixfmt_pack(f, *src++);
            if (f->bytes == 4) {
                memcpy(dst, &v, 4);
            } else if (f->bytes == 2) {
                uint16_t h = (uint16_t)v;
                memcpy(dst, &h, 2);
            } else {
                dst[0] = (uint8_t)v, dst[1] = (uint8_t)(v >> 8), dst[2] = (uint8_t)(v >> 16);
            }
        }
    }
}

/* ---- Layout ---- */

struct layout {
    int w, h;
    /* Pixels per unit of the 640x480 design, and its origin on this screen. */
    float s;
    float ox, oy;
    float mark_cx, mark_cy, mark_scale;
    /* Geometric SDF wordmark metrics. */
    float word_cy, word_h, word_step, word_x0;
    /* Hairline luminous progress capsule metrics. */
    int bar_x, bar_y, bar_w, bar_h;
    float tip_r;
    /* Optional status line below the progress bar (during storage migration). */
    int status_y, status_scale;
    struct rect mark_box, word_box, bar_box, status_box;
};

static inline struct rect rect_of(float x0, float y0, float x1, float y1, int w, int h) {
    struct rect r = {(int)floorf(x0), (int)floorf(y0), (int)ceilf(x1), (int)ceilf(y1)};
    struct rect screen = {0, 0, w, h};
    return rect_clip(r, screen);
}

#define WORD_CHARS 9 /* "GIZLET OS" (8 glyphs + 1 space) */

/* The 640x480 design scaled to W by H and centred: on R36S the mark is
 * 4.8x the viewBox, on R36MAX2 (1024x768) 7.68x. */
static inline void layout_init(struct layout *l, int w, int h) {
    memset(l, 0, sizeof(*l));
    l->w = w, l->h = h;
    float sx = w / 640.0f, sy = h / 480.0f;
    l->s = sx < sy ? sx : sy;
    l->ox = (w - 640 * l->s) / 2, l->oy = (h - 480 * l->s) / 2;

    l->mark_cx = w / 2.0f;
    l->mark_cy = l->oy + 0.41f * 480 * l->s;
    l->mark_scale = 4.8f * l->s;

    l->word_h = 11.5f * l->s;
    if (l->word_h < 8.0f)
        l->word_h = 8.0f;
    l->word_step = l->word_h * 1.65f;
    l->word_cy = l->oy + 0.69f * 480 * l->s;
    l->word_x0 = w / 2.0f - ((WORD_CHARS - 1) * 0.5f) * l->word_step;

    l->bar_w = (int)lroundf(248 * l->s);
    if (l->bar_w > w - 32)
        l->bar_w = w - 32;
    if (l->bar_w < 64)
        l->bar_w = 64;
    l->bar_x = (w - l->bar_w) / 2;
    l->bar_h = (int)lroundf(3.5f * l->s);
    if (l->bar_h < 3)
        l->bar_h = 3;
    l->bar_y = (int)lroundf(l->oy + 0.765f * 480 * l->s);
    l->tip_r = 10.5f * l->s;
    if (l->tip_r < 6.0f)
        l->tip_r = 6.0f;

    /* ViewBox around mark with room for halo, pen-tip spark, and cursor glow. */
    l->mark_box = rect_of(l->mark_cx + (13 - 33) * l->mark_scale, l->mark_cy + (3 - 22) * l->mark_scale,
                          l->mark_cx + (53 - 33) * l->mark_scale, l->mark_cy + (41 - 22) * l->mark_scale, w, h);
    float word_half_w = (WORD_CHARS * 0.5f) * l->word_step + l->word_h;
    l->word_box = rect_of(w / 2.0f - word_half_w, l->word_cy - l->word_h * 0.85f - 2,
                          w / 2.0f + word_half_w, l->word_cy + l->word_h * 0.85f + 2, w, h);
    float pad = l->tip_r + 3;
    l->bar_box = rect_of(l->bar_x - pad, l->bar_y + l->bar_h * 0.5f - pad,
                         l->bar_x + l->bar_w + pad, l->bar_y + l->bar_h * 0.5f + pad, w, h);
    l->status_scale = (int)lroundf(1.5f * l->s);
    if (l->status_scale < 1)
        l->status_scale = 1;
    if (l->status_scale > 3)
        l->status_scale = 3;
    int status_h = 7 * l->status_scale + 4;
    l->status_y = l->bar_box.y1 + (int)lroundf(8 * l->s);
    if (l->status_y + status_h > h - 4)
        l->status_y = h - 4 - status_h;
    if (l->status_y < l->bar_box.y1)
        l->status_y = l->bar_box.y1;
    l->status_box = rect_of(0, (float)l->status_y, (float)w, (float)(l->status_y + status_h), w, h);
}

/* ---- Pixels & Precomputed Layered Aurora Backdrop ---- */

static inline float clampf(float v, float lo, float hi) { return v < lo ? lo : v > hi ? hi : v; }

static inline uint32_t rgb_mix(uint32_t under, uint32_t over, float a) {
    if (a <= 0)
        return under;
    if (a >= 1)
        return over;
    int ia = (int)(a * 256 + 0.5f);
    uint32_t out = 0;
    for (int shift = 0; shift <= 16; shift += 8) {
        int u = (under >> shift) & 0xff, o = (over >> shift) & 0xff;
        out |= (uint32_t)(u + (((o - u) * ia) >> 8)) << shift;
    }
    return out;
}

static inline uint32_t rgb_screen_add(uint32_t base, uint32_t color, float a) {
    if (a <= 0)
        return base;
    if (a > 1)
        a = 1;
    uint32_t out = 0;
    for (int shift = 0; shift <= 16; shift += 8) {
        float b = (float)((base >> shift) & 0xff);
        float c = (float)((color >> shift) & 0xff) * a;
        float v = b + c - (b * c) / 255.0f;
        out |= (uint32_t)clampf(v + 0.5f, 0, 255) << shift;
    }
    return out;
}

/* An ordered dither in [-0.5, 0.5) against banding in the aurora gradient. */
static inline float dither(int x, int y) {
    static const unsigned char bayer[4][4] = {{0, 8, 2, 10}, {12, 4, 14, 6}, {3, 11, 1, 9}, {15, 7, 13, 5}};
    return bayer[y & 3][x & 3] / 16.0f - 0.5f + 1 / 32.0f;
}

static inline float lobe_alpha(float x, float y, float cx, float cy, float r, float a0, float a1) {
    float dx = x - cx, dy = y - cy;
    float d2 = dx * dx + dy * dy;
    if (d2 >= r * r)
        return 0;
    float t = sqrtf(d2) / r;
    if (t < 0.55f)
        return a0 + (a1 - a0) * (t / 0.55f);
    return a1 * (1 - (t - 0.55f) / 0.45f);
}

/* Computes one pixel of the static three-lobe midnight aurora backdrop. */
static inline uint32_t aurora_pixel(const struct layout *l, int x, int y) {
    float px = x + 0.5f, py = y + 0.5f;
    float ny = py / (float)l->h;
    uint32_t base = ny < 0.55f ? rgb_mix(RGB_BASE_TOP, RGB_BASE_MID, ny / 0.55f)
                               : rgb_mix(RGB_BASE_MID, RGB_BASE_BOT, (ny - 0.55f) / 0.45f);
    float a_cobalt = lobe_alpha(px, py, l->w * 0.50f, l->oy + 0.38f * 480 * l->s, 332 * l->s, 0.36f, 0.12f);
    float a_cyan = lobe_alpha(px, py, l->w * 0.31f, l->oy + 0.46f * 480 * l->s, 256 * l->s, 0.20f, 0.06f);
    float a_gold = lobe_alpha(px, py, l->w * 0.68f, l->oy + 0.30f * 480 * l->s, 230 * l->s, 0.13f, 0.04f);

    float noise = dither(x, y);
    uint32_t out = 0;
    for (int shift = 0; shift <= 16; shift += 8) {
        float b = (float)((base >> shift) & 0xff);
        float c1 = (float)((RGB_COBALT >> shift) & 0xff) * a_cobalt;
        b = b + c1 - (b * c1) / 255.0f;
        float c2 = (float)((RGB_CYAN >> shift) & 0xff) * a_cyan;
        b = b + c2 - (b * c2) / 255.0f;
        float c3 = (float)((RGB_SUN >> shift) & 0xff) * a_gold;
        b = b + c3 - (b * c3) / 255.0f;
        out |= (uint32_t)clampf(b + noise + 0.5f, 0, 255) << shift;
    }
    return out;
}

/* Precomputes the full-screen aurora backdrop into BG (same size as canvas). */
static inline void backdrop_fill(const struct layout *l, struct canvas *bg) {
    for (int y = 0; y < bg->h; y++) {
        uint32_t *row = bg->px + (long)y * bg->w;
        for (int x = 0; x < bg->w; x++)
            row[x] = aurora_pixel(l, x, y);
    }
}

/* ---- SDF Primitives ---- */

#define MARK_STROKE 3.85f
#define MARK_PI 3.14159265f

static inline float coverage(float d, float pixel) { return clampf(0.5f - d / pixel, 0, 1); }

/* Signed distance to a butt-capped stroke along an arc of radius R around
 * (CX, CY), starting at angle A0 and sweeping SWEEP radians (+ clockwise). */
static inline float sd_arc_w(float u, float v, float cx, float cy, float r, float a0, float sweep, float half_w) {
    float du = u - cx, dv = v - cy;
    float rho = sqrtf(du * du + dv * dv);
    float radial = fabsf(rho - r) - half_w;
    if (fabsf(sweep) >= 2 * MARK_PI)
        return radial;
    float theta = atan2f(dv, du);
    float delta = sweep >= 0 ? theta - a0 : a0 - theta;
    delta = fmodf(delta, 2 * MARK_PI);
    if (delta < 0)
        delta += 2 * MARK_PI;
    float span = fabsf(sweep);
    float along;
    if (delta <= span) {
        float inside = delta < span - delta ? delta : span - delta;
        along = -inside * r;
    } else {
        float past = delta - span, before = 2 * MARK_PI - delta;
        along = (past < before ? past : before) * r;
    }
    return radial > along ? radial : along;
}

static inline float sd_arc(float u, float v, float cx, float cy, float r, float a0, float sweep) {
    return sd_arc_w(u, v, cx, cy, r, a0, sweep, MARK_STROKE / 2);
}

/* Signed distance to a round-capped segment from (X0, Y0) to (X1, Y1). */
static inline float sd_line_round(float u, float v, float x0, float y0, float x1, float y1, float half_w) {
    float vx = x1 - x0, vy = y1 - y0;
    float wx = u - x0, wy = v - y0;
    float len2 = vx * vx + vy * vy;
    float t = len2 > 1e-8f ? clampf((wx * vx + wy * vy) / len2, 0, 1) : 0;
    float dx = wx - vx * t, dy = wy - vy * t;
    return sqrtf(dx * dx + dy * dy) - half_w;
}

/* Signed distance to a butt-capped axis-aligned stroke. */
static inline float sd_segment(float u, float v, float x0, float y0, float x1, float y1) {
    if (x0 == x1) {
        float lo = y0 < y1 ? y0 : y1, hi = y0 < y1 ? y1 : y0;
        float across = fabsf(u - x0) - MARK_STROKE / 2, along = fmaxf(lo - v, v - hi);
        return fmaxf(across, along);
    }
    float lo = x0 < x1 ? x0 : x1, hi = x0 < x1 ? x1 : x0;
    float across = fabsf(v - y0) - MARK_STROKE / 2, along = fmaxf(lo - u, u - hi);
    return fmaxf(across, along);
}

/* ---- The g_ mark (viewBox 19 9 28 26) ---- */

static inline float sd_ring(float u, float v, float progress) {
    if (progress <= 0)
        return 1e9f;
    return sd_arc(u, v, 27.0f, 18.0f, 5.6f, -MARK_PI / 4, -2 * MARK_PI * progress);
}

#define HOOK_STEM 13.3f
#define HOOK_ARC (MARK_PI / 2 * 6.3f)
#define HOOK_TAIL 4.2f
#define HOOK_JOIN 0.5f

static inline float sd_hook(float u, float v, float progress) {
    float len = progress * (HOOK_STEM + HOOK_ARC + HOOK_TAIL);
    if (len <= 0)
        return 1e9f;
    float stem = len < HOOK_STEM ? len : HOOK_STEM + HOOK_JOIN;
    float d = sd_segment(u, v, 32.6f, 11.7f, 32.6f, 11.7f + stem);
    if (len > HOOK_STEM) {
        float arc = len - HOOK_STEM < HOOK_ARC ? len - HOOK_STEM : HOOK_ARC;
        d = fminf(d, sd_arc(u, v, 26.3f, 25.0f, 6.3f, 0, arc / 6.3f));
    }
    if (len > HOOK_STEM + HOOK_ARC) {
        float tail = fminf(len - HOOK_STEM - HOOK_ARC, HOOK_TAIL);
        d = fminf(d, sd_segment(u, v, 26.3f + HOOK_JOIN, 31.3f, 26.3f - tail, 31.3f));
    }
    return d;
}

/* The cursor: the 9 by 4 rounded rectangle at (37, 29.5), OFFSET units to its left. */
static inline float sd_cursor(float u, float v, float offset) {
    float qx = fabsf(u - (41.5f + offset)) - 3.5f, qy = fabsf(v - 31.5f) - 1.0f;
    float ox = qx > 0 ? qx : 0, oy = qy > 0 ? qy : 0;
    return sqrtf(ox * ox + oy * oy) + fminf(fmaxf(qx, qy), 0) - 1.0f;
}

/* Leading tip point of the active stroke in viewBox coordinates; false when finished. */
static inline bool mark_tip(float ring, float hook, float *tu, float *tv) {
    if (hook > 0.001f && hook < 0.995f) {
        float len = hook * (HOOK_STEM + HOOK_ARC + HOOK_TAIL);
        if (len <= HOOK_STEM) {
            *tu = 32.6f, *tv = 11.7f + len;
        } else if (len <= HOOK_STEM + HOOK_ARC) {
            float a = (len - HOOK_STEM) / 6.3f;
            *tu = 26.3f + cosf(a) * 6.3f, *tv = 25.0f + sinf(a) * 6.3f;
        } else {
            float tail = fminf(len - HOOK_STEM - HOOK_ARC, HOOK_TAIL);
            *tu = 26.3f - tail, *tv = 31.3f;
        }
        return true;
    }
    if (ring > 0.001f && ring < 0.995f) {
        float a = -MARK_PI / 4 - 2 * MARK_PI * ring;
        *tu = 27.0f + cosf(a) * 5.6f, *tv = 18.0f + sinf(a) * 5.6f;
        return true;
    }
    return false;
}

static inline void draw_mark(const struct layout *l, const struct tl_frame *f, struct canvas *c, struct rect clip) {
    struct rect r = rect_clip(clip, l->mark_box);
    if (rect_empty(r))
        return;
    float scale = l->mark_scale * f->scale;
    float pixel = 1 / scale;
    float ring = (float)tl_ease_out(f->draw / 0.58f);
    float hook = (float)tl_ease_out((f->draw - 0.34f) / 0.66f);
    float offset = (float)(1 - tl_ease_out(f->cursor_slide)) * -9.5f;
    float tu = 0, tv = 0;
    bool has_tip = mark_tip(ring, hook, &tu, &tv);
    bool has_sheen = f->sheen > -0.9f && f->sheen < 1.9f && f->draw >= 0.95f;
    float sheen_center = 16.0f + f->sheen * 26.0f;
    float halo_strength = 0.22f * f->glow * clampf(f->draw * 1.4f, 0, 1);

    for (int y = r.y0; y < r.y1; y++) {
        float v = (y + 0.5f - l->mark_cy) / scale + 22;
        for (int x = r.x0; x < r.x1; x++) {
            float u = (x + 0.5f - l->mark_cx) / scale + 33;
            uint32_t *p = c->px + (long)y * c->w + x;

            /* Subtle warm golden aura behind the g. */
            if (halo_strength > 0.002f) {
                float hx = u - 28.5f, hy = v - 22.0f;
                float hd2 = hx * hx + hy * hy;
                if (hd2 < 18.0f * 18.0f) {
                    float fall = 1 - sqrtf(hd2) / 18.0f;
                    *p = rgb_screen_add(*p, RGB_SUN, fall * fall * halo_strength);
                }
            }

            if (u > 17.5f && u < 37.5f && v > 8.0f && v < 36.0f) {
                float d = fminf(sd_ring(u, v, ring), sd_hook(u, v, hook));
                float cov = coverage(d, pixel);
                if (cov > 0) {
                    uint32_t col = RGB_SUN;
                    if (has_sheen) {
                        float band = fabsf((u + (v - 22.0f) * 0.35f) - sheen_center);
                        if (band < 6.5f) {
                            float s = 1 - band / 6.5f;
                            col = rgb_mix(RGB_SUN, RGB_SHEEN, s * s * 0.78f);
                        }
                    }
                    *p = rgb_mix(*p, col, cov);
                }
            }

            if (has_tip) {
                float dx = u - tu, dy = v - tv;
                float td2 = dx * dx + dy * dy;
                if (td2 < 4.6f * 4.6f) {
                    float td = sqrtf(td2) / 4.6f;
                    float core = clampf(1 - td * 2.4f, 0, 1);
                    float glow = (1 - td) * (1 - td);
                    *p = rgb_screen_add(*p, RGB_TIP, glow * 0.85f);
                    *p = rgb_mix(*p, RGB_WHITE, core * 0.9f);
                }
            }

            if (f->cursor_alpha > 0 || f->cursor_pulse > 0) {
                float d = sd_cursor(u, v, offset);
                if (f->cursor_pulse > 0 && d > 0 && d < 2.8f) {
                    float halo = 1 - d / 2.8f;
                    *p = rgb_screen_add(*p, RGB_WHITE, halo * halo * 0.38f * f->cursor_pulse * f->cursor_alpha);
                }
                *p = rgb_mix(*p, RGB_WHITE, coverage(d, pixel) * f->cursor_alpha);
            }
        }
    }
}

/* ---- Crisp SDF Geometric Wordmark: "G I Z L E T   O S" ---- */

/* Signed distance to capital glyph CH in normalized coords u,v in [-0.5, 0.5]. */
static inline float sd_glyph(char ch, float u, float v) {
    const float hw = 0.082f;
    float d = 1e9f;
    switch (ch) {
    case 'G':
        d = fminf(d, sd_arc_w(u, v, 0.0f, -0.13f, 0.33f, -MARK_PI, MARK_PI - 0.24f, hw));
        d = fminf(d, sd_line_round(u, v, -0.33f, -0.13f, -0.33f, 0.13f, hw));
        d = fminf(d, sd_arc_w(u, v, 0.0f, 0.13f, 0.33f, 0.0f, MARK_PI, hw));
        d = fminf(d, sd_line_round(u, v, 0.33f, 0.03f, 0.33f, 0.13f, hw));
        d = fminf(d, sd_line_round(u, v, 0.02f, 0.03f, 0.33f, 0.03f, hw));
        break;
    case 'I':
        d = sd_line_round(u, v, 0.0f, -0.45f, 0.0f, 0.45f, hw);
        break;
    case 'Z':
        d = fminf(d, sd_line_round(u, v, -0.32f, -0.45f, 0.32f, -0.45f, hw));
        d = fminf(d, sd_line_round(u, v, 0.32f, -0.45f, -0.32f, 0.45f, hw));
        d = fminf(d, sd_line_round(u, v, -0.32f, 0.45f, 0.32f, 0.45f, hw));
        break;
    case 'L':
        d = fminf(d, sd_line_round(u, v, -0.28f, -0.45f, -0.28f, 0.45f, hw));
        d = fminf(d, sd_line_round(u, v, -0.28f, 0.45f, 0.30f, 0.45f, hw));
        break;
    case 'E':
        d = fminf(d, sd_line_round(u, v, -0.28f, -0.45f, -0.28f, 0.45f, hw));
        d = fminf(d, sd_line_round(u, v, -0.28f, -0.45f, 0.30f, -0.45f, hw));
        d = fminf(d, sd_line_round(u, v, -0.28f, 0.0f, 0.22f, 0.0f, hw));
        d = fminf(d, sd_line_round(u, v, -0.28f, 0.45f, 0.30f, 0.45f, hw));
        break;
    case 'T':
        d = fminf(d, sd_line_round(u, v, -0.34f, -0.45f, 0.34f, -0.45f, hw));
        d = fminf(d, sd_line_round(u, v, 0.0f, -0.45f, 0.0f, 0.45f, hw));
        break;
    case 'O':
        d = fminf(d, sd_arc_w(u, v, 0.0f, -0.13f, 0.33f, -MARK_PI, MARK_PI, hw));
        d = fminf(d, sd_arc_w(u, v, 0.0f, 0.13f, 0.33f, 0.0f, MARK_PI, hw));
        d = fminf(d, sd_line_round(u, v, -0.33f, -0.13f, -0.33f, 0.13f, hw));
        d = fminf(d, sd_line_round(u, v, 0.33f, -0.13f, 0.33f, 0.13f, hw));
        break;
    case 'S':
        d = fminf(d, sd_arc_w(u, v, 0.0f, -0.225f, 0.225f, MARK_PI / 2, 1.38f * MARK_PI, hw));
        d = fminf(d, sd_arc_w(u, v, 0.0f, 0.225f, 0.225f, -MARK_PI / 2, 1.38f * MARK_PI, hw));
        break;
    default:
        break;
    }
    return d;
}

static inline void draw_wordmark(const struct layout *l, const struct tl_frame *f, struct canvas *c, struct rect clip) {
    struct rect r = rect_clip(clip, l->word_box);
    if (rect_empty(r) || f->word_alpha <= 0.002f)
        return;
    static const char word[WORD_CHARS + 1] = "GIZLET OS";
    float inv_h = 1.0f / l->word_h;
    float pixel = inv_h;
    for (int i = 0; i < WORD_CHARS; i++) {
        if (word[i] == ' ')
            continue;
        float gx = l->word_x0 + i * l->word_step;
        struct rect gbox = rect_clip(r, rect_of(gx - l->word_h * 0.65f, l->word_cy - l->word_h * 0.70f,
                                                gx + l->word_h * 0.65f, l->word_cy + l->word_h * 0.70f, l->w, l->h));
        if (rect_empty(gbox))
            continue;
        for (int y = gbox.y0; y < gbox.y1; y++) {
            float v = (y + 0.5f - l->word_cy) * inv_h;
            uint32_t *row = c->px + (long)y * c->w;
            for (int x = gbox.x0; x < gbox.x1; x++) {
                float u = (x + 0.5f - gx) * inv_h;
                float cov = coverage(sd_glyph(word[i], u, v), pixel);
                if (cov > 0)
                    row[x] = rgb_mix(row[x], RGB_WORD, cov * f->word_alpha);
            }
        }
    }
}

/* ---- The Hairline Luminous Progress Capsule ---- */

static inline uint32_t bar_color(float t) {
    if (t < 0.58f)
        return rgb_mix(RGB_COBALT, RGB_CYAN, t / 0.58f);
    return rgb_mix(RGB_CYAN, RGB_SUN, (t - 0.58f) / 0.42f);
}

static inline float bar_fill(const struct layout *l, float progress) {
    if (progress <= 0.002f)
        return 0;
    float w = l->bar_w * clampf(progress, 0, 1);
    return w < l->bar_h ? (float)l->bar_h : w;
}

static inline float sd_capsule(float x, float y, float x0, float x1, float cy, float r) {
    float cx = clampf(x, x0, x1);
    float dx = x - cx, dy = y - cy;
    return sqrtf(dx * dx + dy * dy) - r;
}

static inline void draw_bar(const struct layout *l, const struct tl_frame *f, struct canvas *c, struct rect clip) {
    struct rect r = rect_clip(clip, l->bar_box);
    if (rect_empty(r) || f->bar_alpha <= 0.002f)
        return;
    float a = f->bar_alpha, h = (float)l->bar_h, radius = h * 0.5f;
    float x0 = l->bar_x + radius, x1 = l->bar_x + l->bar_w - radius, cy = l->bar_y + radius;
    float fill = bar_fill(l, f->progress);
    float tip_x = l->bar_x + fill - radius;
    float tip_r2 = l->tip_r * l->tip_r;

    for (int y = r.y0; y < r.y1; y++) {
        float py = y + 0.5f;
        uint32_t *row = c->px + (long)y * c->w;
        for (int x = r.x0; x < r.x1; x++) {
            float px = x + 0.5f;
            float cov_track = coverage(sd_capsule(px, py, x0, x1, cy, radius), 1.0f);
            if (cov_track > 0)
                row[x] = rgb_mix(row[x], RGB_TRACK, cov_track * a);
            if (fill > 0) {
                float cov_fill = coverage(sd_capsule(px, py, x0, tip_x, cy, radius), 1.0f);
                if (cov_fill > 0) {
                    float t = clampf((px - l->bar_x) / (float)l->bar_w, 0, 1);
                    row[x] = rgb_mix(row[x], bar_color(t), cov_fill * a);
                }
                float dx = px - tip_x, dy = py - cy;
                float d2 = dx * dx + dy * dy;
                if (d2 < tip_r2) {
                    float td = sqrtf(d2) / l->tip_r;
                    float halo = (1 - td) * (1 - td);
                    row[x] = rgb_screen_add(row[x], RGB_SUN, halo * 0.45f * a);
                    if (td < 0.35f) {
                        float core = 1 - td / 0.35f;
                        row[x] = rgb_mix(row[x], RGB_TIP, core * 0.92f * a);
                    }
                }
            }
        }
    }
}

/* ---- Compact 5x7 ASCII Status Line ---- */

/* 5 columns per glyph, bit 0 = top row, bit 6 = bottom row, for ASCII 0x20..0x7e. */
static const uint8_t splash_font5x7[95][5] = {
    {0x00, 0x00, 0x00, 0x00, 0x00}, /* ' ' */
    {0x00, 0x00, 0x5f, 0x00, 0x00}, /* '!' */
    {0x00, 0x07, 0x00, 0x07, 0x00}, /* '"' */
    {0x14, 0x7f, 0x14, 0x7f, 0x14}, /* '#' */
    {0x24, 0x2a, 0x7f, 0x2a, 0x12}, /* '$' */
    {0x23, 0x13, 0x08, 0x64, 0x62}, /* '%' */
    {0x36, 0x49, 0x55, 0x22, 0x50}, /* '&' */
    {0x00, 0x05, 0x03, 0x00, 0x00}, /* '\'' */
    {0x00, 0x1c, 0x22, 0x41, 0x00}, /* '(' */
    {0x00, 0x41, 0x22, 0x1c, 0x00}, /* ')' */
    {0x14, 0x08, 0x3e, 0x08, 0x14}, /* '*' */
    {0x08, 0x08, 0x3e, 0x08, 0x08}, /* '+' */
    {0x00, 0x50, 0x30, 0x00, 0x00}, /* ',' */
    {0x08, 0x08, 0x08, 0x08, 0x08}, /* '-' */
    {0x00, 0x60, 0x60, 0x00, 0x00}, /* '.' */
    {0x20, 0x10, 0x08, 0x04, 0x02}, /* '/' */
    {0x3e, 0x51, 0x49, 0x45, 0x3e}, /* '0' */
    {0x00, 0x42, 0x7f, 0x40, 0x00}, /* '1' */
    {0x42, 0x61, 0x51, 0x49, 0x46}, /* '2' */
    {0x21, 0x41, 0x45, 0x4b, 0x31}, /* '3' */
    {0x18, 0x14, 0x12, 0x7f, 0x10}, /* '4' */
    {0x27, 0x45, 0x45, 0x45, 0x39}, /* '5' */
    {0x3c, 0x4a, 0x49, 0x49, 0x30}, /* '6' */
    {0x01, 0x71, 0x09, 0x05, 0x03}, /* '7' */
    {0x36, 0x49, 0x49, 0x49, 0x36}, /* '8' */
    {0x06, 0x49, 0x49, 0x29, 0x1e}, /* '9' */
    {0x00, 0x36, 0x36, 0x00, 0x00}, /* ':' */
    {0x00, 0x56, 0x36, 0x00, 0x00}, /* ';' */
    {0x08, 0x14, 0x22, 0x41, 0x00}, /* '<' */
    {0x14, 0x14, 0x14, 0x14, 0x14}, /* '=' */
    {0x00, 0x41, 0x22, 0x14, 0x08}, /* '>' */
    {0x02, 0x01, 0x51, 0x09, 0x06}, /* '?' */
    {0x32, 0x49, 0x79, 0x41, 0x3e}, /* '@' */
    {0x7e, 0x11, 0x11, 0x11, 0x7e}, /* 'A' */
    {0x7f, 0x49, 0x49, 0x49, 0x36}, /* 'B' */
    {0x3e, 0x41, 0x41, 0x41, 0x22}, /* 'C' */
    {0x7f, 0x41, 0x41, 0x22, 0x1c}, /* 'D' */
    {0x7f, 0x49, 0x49, 0x49, 0x41}, /* 'E' */
    {0x7f, 0x09, 0x09, 0x09, 0x01}, /* 'F' */
    {0x3e, 0x41, 0x49, 0x49, 0x7a}, /* 'G' */
    {0x7f, 0x08, 0x08, 0x08, 0x7f}, /* 'H' */
    {0x00, 0x41, 0x7f, 0x41, 0x00}, /* 'I' */
    {0x20, 0x40, 0x41, 0x3f, 0x01}, /* 'J' */
    {0x7f, 0x08, 0x14, 0x22, 0x41}, /* 'K' */
    {0x7f, 0x40, 0x40, 0x40, 0x40}, /* 'L' */
    {0x7f, 0x02, 0x0c, 0x02, 0x7f}, /* 'M' */
    {0x7f, 0x04, 0x08, 0x10, 0x7f}, /* 'N' */
    {0x3e, 0x41, 0x41, 0x41, 0x3e}, /* 'O' */
    {0x7f, 0x09, 0x09, 0x09, 0x06}, /* 'P' */
    {0x3e, 0x41, 0x51, 0x21, 0x5e}, /* 'Q' */
    {0x7f, 0x09, 0x19, 0x29, 0x46}, /* 'R' */
    {0x46, 0x49, 0x49, 0x49, 0x31}, /* 'S' */
    {0x01, 0x01, 0x7f, 0x01, 0x01}, /* 'T' */
    {0x3f, 0x40, 0x40, 0x40, 0x3f}, /* 'U' */
    {0x1f, 0x20, 0x40, 0x20, 0x1f}, /* 'V' */
    {0x3f, 0x40, 0x38, 0x40, 0x3f}, /* 'W' */
    {0x63, 0x14, 0x08, 0x14, 0x63}, /* 'X' */
    {0x07, 0x08, 0x70, 0x08, 0x07}, /* 'Y' */
    {0x61, 0x51, 0x49, 0x45, 0x43}, /* 'Z' */
    {0x00, 0x7f, 0x41, 0x41, 0x00}, /* '[' */
    {0x02, 0x04, 0x08, 0x10, 0x20}, /* '\\' */
    {0x00, 0x41, 0x41, 0x7f, 0x00}, /* ']' */
    {0x04, 0x02, 0x01, 0x02, 0x04}, /* '^' */
    {0x40, 0x40, 0x40, 0x40, 0x40}, /* '_' */
    {0x00, 0x01, 0x02, 0x04, 0x00}, /* '`' */
    {0x20, 0x54, 0x54, 0x54, 0x78}, /* 'a' */
    {0x7f, 0x48, 0x44, 0x44, 0x38}, /* 'b' */
    {0x38, 0x44, 0x44, 0x44, 0x20}, /* 'c' */
    {0x38, 0x44, 0x44, 0x48, 0x7f}, /* 'd' */
    {0x38, 0x54, 0x54, 0x54, 0x18}, /* 'e' */
    {0x08, 0x7e, 0x09, 0x01, 0x02}, /* 'f' */
    {0x0c, 0x52, 0x52, 0x52, 0x3e}, /* 'g' */
    {0x7f, 0x08, 0x04, 0x04, 0x78}, /* 'h' */
    {0x00, 0x44, 0x7d, 0x40, 0x00}, /* 'i' */
    {0x20, 0x40, 0x44, 0x3d, 0x00}, /* 'j' */
    {0x7f, 0x10, 0x28, 0x44, 0x00}, /* 'k' */
    {0x00, 0x41, 0x7f, 0x40, 0x00}, /* 'l' */
    {0x7c, 0x04, 0x18, 0x04, 0x78}, /* 'm' */
    {0x7c, 0x08, 0x04, 0x04, 0x78}, /* 'n' */
    {0x38, 0x44, 0x44, 0x44, 0x38}, /* 'o' */
    {0x7c, 0x14, 0x14, 0x14, 0x08}, /* 'p' */
    {0x08, 0x14, 0x14, 0x18, 0x7c}, /* 'q' */
    {0x7c, 0x08, 0x04, 0x04, 0x08}, /* 'r' */
    {0x48, 0x54, 0x54, 0x54, 0x20}, /* 's' */
    {0x04, 0x3f, 0x44, 0x40, 0x20}, /* 't' */
    {0x3c, 0x40, 0x40, 0x20, 0x7c}, /* 'u' */
    {0x1c, 0x20, 0x40, 0x20, 0x1c}, /* 'v' */
    {0x3c, 0x40, 0x30, 0x40, 0x3c}, /* 'w' */
    {0x44, 0x28, 0x10, 0x28, 0x44}, /* 'x' */
    {0x0c, 0x50, 0x50, 0x50, 0x3c}, /* 'y' */
    {0x44, 0x64, 0x54, 0x4c, 0x44}, /* 'z' */
    {0x00, 0x08, 0x36, 0x41, 0x00}, /* '{' */
    {0x00, 0x00, 0x7f, 0x00, 0x00}, /* '|' */
    {0x00, 0x41, 0x36, 0x08, 0x00}, /* '}' */
    {0x08, 0x04, 0x08, 0x10, 0x08}, /* '~' */
};

static inline void draw_status(const struct layout *l, const struct tl_frame *f, struct canvas *c, struct rect clip) {
    if (!f->status[0] || f->bar_alpha <= 0.002f)
        return;
    struct rect r = rect_clip(clip, l->status_box);
    if (rect_empty(r))
        return;
    size_t len = strlen(f->status);
    int scale = l->status_scale;
    while (scale > 1 && (int)len * 6 * scale - scale > l->w - 24)
        scale--;
    int step = 6 * scale;
    int text_w = (int)len * step - scale;
    int x0 = (l->w - text_w) / 2;
    int y0 = l->status_y + 2 + ((l->status_scale - scale) * 7) / 2;
    float alpha = f->bar_alpha * 0.92f;
    for (size_t i = 0; i < len; i++) {
        unsigned char ch = (unsigned char)f->status[i];
        if (ch < 0x20 || ch > 0x7e)
            ch = '?';
        const uint8_t *cols = splash_font5x7[ch - 0x20];
        int gx = x0 + (int)i * step;
        if (gx + 5 * scale <= r.x0 || gx >= r.x1)
            continue;
        for (int cx = 0; cx < 5; cx++) {
            uint8_t bits = cols[cx];
            if (!bits)
                continue;
            for (int cy = 0; cy < 7; cy++) {
                if (!(bits & (1u << cy)))
                    continue;
                int px0 = gx + cx * scale;
                int py0 = y0 + cy * scale;
                int px1 = px0 + scale;
                int py1 = py0 + scale;
                if (px0 < r.x0)
                    px0 = r.x0;
                if (py0 < r.y0)
                    py0 = r.y0;
                if (px1 > r.x1)
                    px1 = r.x1;
                if (py1 > r.y1)
                    py1 = r.y1;
                for (int y = py0; y < py1; y++) {
                    uint32_t *row = c->px + (long)y * c->w;
                    for (int x = px0; x < px1; x++)
                        row[x] = rgb_mix(row[x], RGB_STATUS, alpha);
                }
            }
        }
    }
}

/* ---- A whole frame ---- */

/* Paints CLIP of frame F using the precomputed aurora backdrop BG. */
static inline void paint(const struct layout *l, const struct canvas *bg, const struct tl_frame *f, struct canvas *c,
                         struct rect clip) {
    clip = rect_clip(clip, canvas_rect(c));
    if (rect_empty(clip))
        return;
    if (f->glow >= 0.999f) {
        size_t span = (size_t)(clip.x1 - clip.x0) * sizeof(uint32_t);
        for (int y = clip.y0; y < clip.y1; y++)
            memcpy(c->px + (long)y * c->w + clip.x0, bg->px + (long)y * bg->w + clip.x0, span);
    } else {
        for (int y = clip.y0; y < clip.y1; y++) {
            const uint32_t *src = bg->px + (long)y * bg->w;
            uint32_t *dst = c->px + (long)y * c->w;
            for (int x = clip.x0; x < clip.x1; x++)
                dst[x] = rgb_mix(RGB_BASE_BOT, src[x], f->glow);
        }
    }
    draw_mark(l, f, c, clip);
    draw_wordmark(l, f, c, clip);
    draw_bar(l, f, c, clip);
    draw_status(l, f, c, clip);
    if (f->master < 1) {
        int m = (int)(clampf(f->master, 0, 1) * 256 + 0.5f);
        for (int y = clip.y0; y < clip.y1; y++) {
            uint32_t *p = c->px + (long)y * c->w;
            for (int x = clip.x0; x < clip.x1; x++) {
                uint32_t v = p[x];
                p[x] = ((((v >> 16) & 0xff) * m >> 8) << 16) | ((((v >> 8) & 0xff) * m >> 8) << 8) |
                       ((v & 0xff) * m >> 8);
            }
        }
    }
}

/* ---- What changed between two frames ---- */

#define DAMAGE_ALL 1u
#define DAMAGE_MARK 2u
#define DAMAGE_WORD 4u
#define DAMAGE_BAR 8u
#define DAMAGE_STATUS 16u

static inline unsigned frame_damage(const struct layout *l, const struct tl_frame *prev, const struct tl_frame *cur) {
    if (!prev || prev->master != cur->master || prev->glow != cur->glow)
        return DAMAGE_ALL;
    unsigned damage = 0;
    if (prev->draw != cur->draw || prev->scale != cur->scale || prev->cursor_alpha != cur->cursor_alpha ||
        prev->cursor_slide != cur->cursor_slide || prev->cursor_pulse != cur->cursor_pulse || prev->sheen != cur->sheen)
        damage |= DAMAGE_MARK;
    if (prev->word_alpha != cur->word_alpha)
        damage |= DAMAGE_WORD;
    if (prev->bar_alpha != cur->bar_alpha ||
        lroundf(bar_fill(l, prev->progress) * 4) != lroundf(bar_fill(l, cur->progress) * 4))
        damage |= DAMAGE_BAR;
    if (strcmp(prev->status, cur->status) != 0 || ((prev->status[0] || cur->status[0]) && prev->bar_alpha != cur->bar_alpha))
        damage |= DAMAGE_STATUS;
    return damage;
}

#define DAMAGE_RECTS 4

static inline int damage_rects(const struct layout *l, unsigned damage, struct rect *out) {
    int n = 0;
    if (damage & DAMAGE_ALL) {
        struct rect all = {0, 0, l->w, l->h};
        out[n++] = all;
        return n;
    }
    if (damage & DAMAGE_MARK)
        out[n++] = l->mark_box;
    if (damage & DAMAGE_WORD)
        out[n++] = l->word_box;
    if (damage & DAMAGE_BAR)
        out[n++] = l->bar_box;
    if (damage & DAMAGE_STATUS)
        out[n++] = l->status_box;
    return n;
}

#endif
