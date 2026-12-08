/* Drawing the boot splash into a 0xRRGGBB canvas and copying it to the
 * framebuffer in its own pixel format. Everything is geometry: the g_ mark
 * as signed distances of its strokes (the brand mark's viewBox 19 9 28 26),
 * text in Spleen 8x16 at a whole-number scale, and the bar. Pure functions,
 * tested on the computer running Bazel (render_test.c). */
#ifndef GIZLET_SPLASH_RENDER_H
#define GIZLET_SPLASH_RENDER_H

#include <math.h>
#include <stdbool.h>
#include <stdint.h>
#include <string.h>

#include "font.h"
#include "timeline.h"

#define RGB_BLACK 0x000000u
#define RGB_CANVAS 0x090b10u
#define RGB_SUN 0xffd23au
#define RGB_COBALT 0x2b45ffu
#define RGB_COBALT_BRIGHT 0x6b8affu
#define RGB_MINT 0x3ddc97u
#define RGB_INK 0xeef1f7u
#define RGB_WHITE 0xffffffu
#define RGB_DIM 0x6f788du
#define RGB_ARG 0x7c8599u
#define RGB_TRACK 0x1c202bu
#define RGB_TIP 0xfff8d6u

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
static inline struct rect rect_union(struct rect a, struct rect b) {
    if (rect_empty(a))
        return b;
    if (rect_empty(b))
        return a;
    struct rect r = {a.x0 < b.x0 ? a.x0 : b.x0, a.y0 < b.y0 ? a.y0 : b.y0,
                     a.x1 > b.x1 ? a.x1 : b.x1, a.y1 > b.y1 ? a.y1 : b.y1};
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
    /* Glyph scale and cell. */
    int k, gw, gh;
    int line_h;
    int term_x, term_w;
    /* Centre of the first row. */
    float term_y;
    int bar_x, bar_y, bar_w, bar_h;
    float word_y;
    float mark_cx, mark_cy, mark_scale;
    float glow_cx, glow_cy, glow_r0, glow_r1;
    struct rect glow_box, mark_box, row_box[TL_VISIBLE], footer_box;
};

static inline struct rect rect_of(float x0, float y0, float x1, float y1, int w, int h) {
    struct rect r = {(int)floorf(x0), (int)floorf(y0), (int)ceilf(x1), (int)ceilf(y1)};
    struct rect screen = {0, 0, w, h};
    return rect_clip(r, screen);
}

/* The 640x480 design scaled to W by H and centred: on R36S V30 the mark is
 * 4.0x the viewBox with 1x glyphs, on R36MAX2 (1024x768) 6.4x with 2x glyphs. */
static inline void layout_init(struct layout *l, int w, int h) {
    memset(l, 0, sizeof(*l));
    l->w = w, l->h = h;
    float sx = w / 640.0f, sy = h / 480.0f;
    l->s = sx < sy ? sx : sy;
    l->ox = (w - 640 * l->s) / 2, l->oy = (h - 480 * l->s) / 2;
    l->k = (int)(l->s * 1.25f);
    if (l->k < 1)
        l->k = 1;
    l->gw = FONT_WIDTH * l->k, l->gh = FONT_HEIGHT * l->k;
    l->line_h = l->gh + 8;
    int term = (int)(416 * l->s) / l->gw * l->gw;
    if (term < 44 * l->gw)
        term = 44 * l->gw;
    if (term > w - 2 * l->gw)
        term = (w - 2 * l->gw) / l->gw * l->gw;
    l->term_w = term;
    l->term_x = (w - term) / 2;
    l->term_y = l->oy + 266 * l->s;
    l->bar_w = term, l->bar_x = l->term_x;
    l->bar_h = 2 + 2 * l->k;
    l->bar_y = (int)lroundf(l->oy + 392 * l->s);
    l->word_y = l->oy + 424 * l->s;
    l->mark_cx = w / 2.0f, l->mark_cy = l->oy + 0.33f * 480 * l->s;
    l->mark_scale = 4.0f * l->s;
    l->glow_cx = w / 2.0f, l->glow_cy = l->oy + 0.34f * 480 * l->s;
    l->glow_r0 = 8 * l->s, l->glow_r1 = 195 * l->s;
    l->glow_box = rect_of(l->glow_cx - l->glow_r1, l->glow_cy - l->glow_r1, l->glow_cx + l->glow_r1,
                          l->glow_cy + l->glow_r1, w, h);
    /* The viewBox around the mark with room for its edges and the cursor's glow. */
    l->mark_box = rect_of(l->mark_cx + (17 - 33) * l->mark_scale, l->mark_cy + (7 - 22) * l->mark_scale,
                          l->mark_cx + (49 - 33) * l->mark_scale, l->mark_cy + (37 - 22) * l->mark_scale, w, h);
    l->footer_box = rect_of(l->bar_x - 2 * l->bar_h, l->bar_y - 2 * l->bar_h, l->bar_x + l->bar_w + 2 * l->bar_h,
                            l->word_y + l->gh / 2.0f + 2, w, h);
    /* On a small screen, where glyphs cannot shrink below 1x, the rows move up to clear the bar. */
    float lowest = l->footer_box.y0 - (TL_VISIBLE - 0.5f) * l->line_h - 2;
    if (l->term_y > lowest)
        l->term_y = lowest;
    for (int i = 0; i < TL_VISIBLE; i++) {
        float y = l->term_y + i * l->line_h;
        l->row_box[i] = rect_of(l->term_x - l->gw, y - l->line_h / 2.0f, l->term_x + l->term_w + l->gw,
                                y + l->line_h / 2.0f, w, h);
    }
}

/* ---- Pixels ---- */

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

static inline void blend(struct canvas *c, struct rect clip, int x, int y, uint32_t rgb, float a) {
    if (x < clip.x0 || y < clip.y0 || x >= clip.x1 || y >= clip.y1 || a <= 0)
        return;
    uint32_t *p = c->px + (long)y * c->w + x;
    *p = rgb_mix(*p, rgb, a);
}

/* An ordered dither in [-0.5, 0.5) against banding in the glow. */
static inline float dither(int x, int y) {
    static const unsigned char bayer[4][4] = {{0, 8, 2, 10}, {12, 4, 14, 6}, {3, 11, 1, 9}, {15, 7, 13, 5}};
    return bayer[y & 3][x & 3] / 16.0f - 0.5f + 1 / 32.0f;
}

/* The canvas colour with the cobalt glow at strength GLOW. */
static inline uint32_t background_at(const struct layout *l, int x, int y, float glow) {
    if (glow <= 0)
        return RGB_CANVAS;
    float dx = x + 0.5f - l->glow_cx, dy = y + 0.5f - l->glow_cy;
    float d2 = dx * dx + dy * dy;
    if (d2 >= l->glow_r1 * l->glow_r1)
        return RGB_CANVAS;
    float t = clampf((sqrtf(d2) - l->glow_r0) / (l->glow_r1 - l->glow_r0), 0, 1);
    /* The stops of the design: 13% at the centre, 3.6% at 55%, none at the edge. */
    float a = t < 0.55f ? 0.13f + (0.0364f - 0.13f) * (t / 0.55f) : 0.0364f * (1 - (t - 0.55f) / 0.45f);
    a *= glow;
    float noise = dither(x, y);
    uint32_t out = 0;
    for (int shift = 0; shift <= 16; shift += 8) {
        float u = (RGB_CANVAS >> shift) & 0xff, o = (RGB_COBALT >> shift) & 0xff;
        float v = u + (o - u) * a + noise;
        out |= (uint32_t)clampf(v + 0.5f, 0, 255) << shift;
    }
    return out;
}

/* ---- The g_ mark ---- */

#define MARK_STROKE 3.85f
#define MARK_PI 3.14159265f

/* Signed distance (viewBox units) to a butt-capped stroke along an arc of
 * radius R around (CX, CY), starting at angle A0 and sweeping SWEEP radians
 * (positive: clockwise on screen). */
static inline float sd_arc(float u, float v, float cx, float cy, float r, float a0, float sweep) {
    float du = u - cx, dv = v - cy;
    float rho = sqrtf(du * du + dv * dv);
    float radial = fabsf(rho - r) - MARK_STROKE / 2;
    if (fabsf(sweep) >= 2 * MARK_PI)
        return radial;
    float theta = atan2f(dv, du);
    /* How far past the start, in the sweep's direction. */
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

/* Signed distance to a butt-capped stroke from (X0, Y0) to (X1, Y1), axis aligned. */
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

/* The g's ring at PROGRESS (0-1): drawn counter-clockwise from the upper right. */
static inline float sd_ring(float u, float v, float progress) {
    if (progress <= 0)
        return 1e9f;
    return sd_arc(u, v, 27.0f, 18.0f, 5.6f, -MARK_PI / 4, -2 * MARK_PI * progress);
}

#define HOOK_STEM 13.3f
#define HOOK_ARC (MARK_PI / 2 * 6.3f)
#define HOOK_TAIL 4.2f
/* Where two pieces meet, the first runs on this far under the next: two
 * half-covered edges on one line would leave a faint seam. */
#define HOOK_JOIN 0.5f

/* The g's stem, quarter arc and tail at PROGRESS (0-1) of their length. */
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

static inline float coverage(float d, float pixel) { return clampf(0.5f - d / pixel, 0, 1); }

static inline void draw_mark(const struct layout *l, const struct tl_frame *f, struct canvas *c, struct rect clip) {
    struct rect r = rect_clip(clip, l->mark_box);
    if (rect_empty(r))
        return;
    float scale = l->mark_scale * f->scale;
    float pixel = 1 / scale;
    float ring = (float)tl_ease_out(f->draw / 0.58f);
    float hook = (float)tl_ease_out((f->draw - 0.36f) / 0.64f);
    float offset = (float)(1 - tl_ease_out(f->cursor_slide)) * -9.5f;
    for (int y = r.y0; y < r.y1; y++) {
        float v = (y + 0.5f - l->mark_cy) / scale + 22;
        for (int x = r.x0; x < r.x1; x++) {
            float u = (x + 0.5f - l->mark_cx) / scale + 33;
            uint32_t *p = c->px + (long)y * c->w + x;
            if (u > 17.5f && u < 37.5f) {
                float d = fminf(sd_ring(u, v, ring), sd_hook(u, v, hook));
                *p = rgb_mix(*p, RGB_SUN, coverage(d, pixel));
            }
            if (f->cursor_alpha > 0 || f->cursor_pulse > 0) {
                float d = sd_cursor(u, v, offset);
                if (f->cursor_pulse > 0 && d > 0 && d < 1.6f) {
                    float halo = 1 - d / 1.6f;
                    *p = rgb_mix(*p, RGB_WHITE, halo * halo * 0.35f * f->cursor_pulse * f->cursor_alpha);
                }
                *p = rgb_mix(*p, RGB_WHITE, coverage(d, pixel) * f->cursor_alpha);
            }
        }
    }
}

/* ---- Text ---- */

/* Draws N characters of S with the top left at (X, Y), each pixel of the font K
 * by K; returns the x after the last one. */
static inline int draw_text(struct canvas *c, struct rect clip, int x, int y, int k, const char *s, int n,
                            uint32_t rgb, float a) {
    for (int i = 0; i < n; i++, x += FONT_WIDTH * k) {
        unsigned char ch = (unsigned char)s[i];
        if (ch < FONT_FIRST || ch > FONT_LAST)
            ch = '?';
        if (ch == ' ' || a <= 0)
            continue;
        struct rect cell = {x, y, x + FONT_WIDTH * k, y + FONT_HEIGHT * k};
        if (rect_empty(rect_clip(cell, clip)))
            continue;
        const unsigned char *glyph = font_glyphs[ch - FONT_FIRST];
        for (int row = 0; row < FONT_HEIGHT; row++) {
            for (int col = 0; col < FONT_WIDTH; col++) {
                if (!(glyph[row] & (0x80 >> col)))
                    continue;
                for (int dy = 0; dy < k; dy++)
                    for (int dx = 0; dx < k; dx++)
                        blend(c, clip, x + col * k + dx, y + row * k + dy, rgb, a);
            }
        }
    }
    return x;
}

#define ROW_MAX 64

/* A stream line as text and a colour per character: the verb in six columns,
 * the target in sixteen and the argument (MODE on the init line). */
static inline int row_text(const struct tl_line *line, const char *mode, char *text, uint32_t *colors) {
    bool ready = line == &tl_ready;
    const char *arg = line->arg ? line->arg : mode;
    bool bright = !strcmp(line->verb, "init") || !strcmp(line->verb, "link") || !strcmp(line->verb, "sync");
    int n = 0;
#define PUT(str, width, color)                                                                                         \
    do {                                                                                                               \
        const char *p_ = (str);                                                                                        \
        int w_ = 0;                                                                                                    \
        for (; *p_ && n < ROW_MAX - 1; p_++, w_++)                                                                     \
            text[n] = *p_, colors[n++] = (color);                                                                      \
        for (; w_ < (width) && n < ROW_MAX - 1; w_++)                                                                  \
            text[n] = ' ', colors[n++] = (color);                                                                      \
    } while (0)
    PUT(line->verb, 6, ready ? RGB_SUN : RGB_COBALT_BRIGHT);
    PUT(" ", 1, RGB_INK);
    PUT(line->target, arg[0] ? 16 : 0, ready ? RGB_WHITE : RGB_INK);
    if (arg[0]) {
        PUT(" ", 1, RGB_INK);
        PUT(arg, 0, bright ? RGB_SUN : RGB_ARG);
    }
#undef PUT
    text[n] = '\0';
    return n;
}

/* The characters a row shows. */
static inline int row_shown(const struct tl_row *row, const char *mode) {
    char text[ROW_MAX];
    uint32_t colors[ROW_MAX];
    return tl_typed_chars(row->typed, row_text(row->line, mode, text, colors));
}

static inline void draw_row(const struct layout *l, const struct tl_row *row, int slot, float alpha, const char *mode,
                            struct canvas *c, struct rect clip) {
    clip = rect_clip(clip, l->row_box[slot]);
    if (rect_empty(clip))
        return;
    char text[ROW_MAX];
    uint32_t colors[ROW_MAX];
    int n = row_text(row->line, mode, text, colors);
    int shown = tl_typed_chars(row->typed, n);
    float a = alpha * row->alpha;
    int y = (int)lroundf(l->term_y + slot * l->line_h) - l->gh / 2;
    int x = l->term_x;
    for (int i = 0; i < shown; i++)
        x = draw_text(c, clip, x, y, l->k, &text[i], 1, colors[i], a);
    if (row->caret) {
        int cx = x + 3 * l->k, cy = y + 2 * l->k;
        for (int py = cy; py < cy + 12 * l->k; py++)
            for (int px = cx; px < cx + 6 * l->k; px++)
                blend(c, clip, px, py, RGB_WHITE, a);
    } else if (row->ok) {
        draw_text(c, clip, l->term_x + l->term_w - 4 * l->gw, y, l->k, "[OK]", 4, RGB_MINT, a);
    }
}

/* ---- The bar and the wordmark ---- */

static inline uint32_t bar_color(float t) {
    if (t < 0.72f)
        return rgb_mix(RGB_COBALT, RGB_COBALT_BRIGHT, t / 0.72f);
    return rgb_mix(RGB_COBALT_BRIGHT, RGB_SUN, (t - 0.72f) / 0.28f);
}

/* The bar's filled width in pixels at PROGRESS; 0 while nothing shows. */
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

static const char wordmark[] = "G I Z L E T   O S";

static inline void draw_footer(const struct layout *l, const struct tl_frame *f, struct canvas *c, struct rect clip) {
    struct rect r = rect_clip(clip, l->footer_box);
    if (rect_empty(r) || f->bar_alpha <= 0)
        return;
    float a = f->bar_alpha, h = (float)l->bar_h, radius = h / 2;
    float x0 = l->bar_x + radius, x1 = l->bar_x + l->bar_w - radius, cy = l->bar_y + radius;
    float fill = bar_fill(l, f->progress);
    float tip_x = l->bar_x + fill - radius, tip_r = h * 0.62f;
    for (int y = r.y0; y < r.y1 && y < l->bar_y + 2 * l->bar_h; y++) {
        for (int x = r.x0; x < r.x1; x++) {
            float px = x + 0.5f, py = y + 0.5f;
            uint32_t *p = c->px + (long)y * c->w + x;
            *p = rgb_mix(*p, RGB_TRACK, coverage(sd_capsule(px, py, x0, x1, cy, radius), 1) * a);
            if (fill > 0) {
                float t = (px - l->bar_x) / l->bar_w;
                *p = rgb_mix(*p, bar_color(clampf(t, 0, 1)),
                             coverage(sd_capsule(px, py, x0, l->bar_x + fill - radius, cy, radius), 1) * a);
                *p = rgb_mix(*p, RGB_TIP, coverage(sd_capsule(px, py, tip_x, tip_x, cy, tip_r), 1) * a);
            }
        }
    }
    int n = (int)sizeof(wordmark) - 1;
    int wx = (l->w - n * l->gw) / 2, wy = (int)lroundf(l->word_y) - l->gh / 2;
    draw_text(c, r, wx, wy, l->k, wordmark, n, RGB_DIM, a);
}

/* ---- A whole frame ---- */

/* Paints CLIP of frame F: the background and glow, the mark, the stream, the
 * bar and the wordmark, then the fade. */
static inline void paint(const struct layout *l, const struct tl_frame *f, const char *mode, struct canvas *c,
                         struct rect clip) {
    clip = rect_clip(clip, canvas_rect(c));
    if (rect_empty(clip))
        return;
    for (int y = clip.y0; y < clip.y1; y++) {
        uint32_t *p = c->px + (long)y * c->w;
        for (int x = clip.x0; x < clip.x1; x++)
            p[x] = background_at(l, x, y, f->glow);
    }
    draw_mark(l, f, c, clip);
    for (int i = 0; i < f->rows; i++)
        draw_row(l, &f->row[i], i, f->stream_alpha, mode, c, clip);
    draw_footer(l, f, c, clip);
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
#define DAMAGE_ROW(i) (4u << (i))
#define DAMAGE_FOOTER (4u << TL_VISIBLE)
#define DAMAGE_GLOW (8u << TL_VISIBLE)

static inline bool row_same(const struct tl_row *a, const struct tl_row *b, const char *mode) {
    return a->line == b->line && a->index == b->index && a->ok == b->ok && a->caret == b->caret &&
           a->alpha == b->alpha && row_shown(a, mode) == row_shown(b, mode);
}

/* The parts of the screen that differ from PREV (NULL: nothing drawn yet) to CUR. */
static inline unsigned frame_damage(const struct layout *l, const struct tl_frame *prev, const struct tl_frame *cur,
                                    const char *mode) {
    if (!prev || prev->master != cur->master)
        return DAMAGE_ALL;
    unsigned damage = prev->glow != cur->glow ? DAMAGE_GLOW : 0;
    if (prev->draw != cur->draw || prev->scale != cur->scale || prev->cursor_alpha != cur->cursor_alpha ||
        prev->cursor_slide != cur->cursor_slide || prev->cursor_pulse != cur->cursor_pulse)
        damage |= DAMAGE_MARK;
    for (int i = 0; i < TL_VISIBLE; i++) {
        bool a = i < prev->rows, b = i < cur->rows;
        if (a != b || (a && (prev->stream_alpha != cur->stream_alpha || !row_same(&prev->row[i], &cur->row[i], mode))))
            damage |= DAMAGE_ROW(i);
    }
    if (prev->bar_alpha != cur->bar_alpha ||
        lroundf(bar_fill(l, prev->progress) * 4) != lroundf(bar_fill(l, cur->progress) * 4))
        damage |= DAMAGE_FOOTER;
    return damage;
}

#define DAMAGE_RECTS (3 + TL_VISIBLE)

/* The rectangles DAMAGE covers, at most DAMAGE_RECTS; returns how many. */
static inline int damage_rects(const struct layout *l, unsigned damage, struct rect *out) {
    int n = 0;
    if (damage & DAMAGE_ALL) {
        struct rect all = {0, 0, l->w, l->h};
        out[n++] = all;
        return n;
    }
    if (damage & DAMAGE_GLOW)
        out[n++] = l->glow_box;
    if (damage & DAMAGE_MARK)
        out[n++] = l->mark_box;
    for (int i = 0; i < TL_VISIBLE; i++)
        if (damage & DAMAGE_ROW(i))
            out[n++] = l->row_box[i];
    if (damage & DAMAGE_FOOTER)
        out[n++] = l->footer_box;
    return n;
}

#endif
