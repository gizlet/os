/*
 * Pure SDF renderer for Gizlet OS early-boot battery guard and offline
 * charging UI on a pure black (#000000) canvas, reusing render.h primitives
 * and splash_font5x7. Tested on the host in render_test.c.
 */
#ifndef GIZLET_SPLASH_BOOT_GUARD_RENDER_H
#define GIZLET_SPLASH_BOOT_GUARD_RENDER_H

#include <math.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

#include "boot_guard.h"
#include "render.h"

#define BG_RGB_FRAME 0xd8e0ecu
#define BG_RGB_FRAME_FULL 0x34e87au
#define BG_RGB_CAVITY 0x10141cu
#define BG_RGB_GREEN 0x2ee070u
#define BG_RGB_GREEN_HI 0x86ffb0u
#define BG_RGB_AMBER 0xffb732u
#define BG_RGB_AMBER_HI 0xffe28au
#define BG_RGB_RED 0xff4545u
#define BG_RGB_RED_HI 0xff9a9au
#define BG_RGB_RED_DARK 0x9e2222u
#define BG_RGB_TEXT 0xf2f6ffu
#define BG_RGB_HINT 0x7e8ba4u
#define BG_RGB_SUBTEXT 0xc8d2e4u
#define BG_RGB_BOLT_OUTLINE 0x0a0e14u

struct bg_render_params {
    enum bg_mode mode;
    int percent; /* 0..100, or -1 when fuel gauge is unavailable */
    bool is_full;
    float fade_alpha;    /* 0..1 master fade */
    float hold_progress; /* 0..1 power-key hold progress */
    float anim_sec;      /* seconds elapsed for animation */
};

/* Signed distance to a rounded rectangle centered at (CX, CY) with half-sizes
 * (HX, HY) and corner radius R. */
static inline float bg_sd_rrect(float x, float y, float cx, float cy, float hx, float hy, float r) {
    float qx = fabsf(x - cx) - (hx - r);
    float qy = fabsf(y - cy) - (hy - r);
    float ox = qx > 0.0f ? qx : 0.0f;
    float oy = qy > 0.0f ? qy : 0.0f;
    return sqrtf(ox * ox + oy * oy) + fminf(fmaxf(qx, qy), 0.0f) - r;
}

/* Signed distance to a triangle (AX,AY)-(BX,BY)-(CX,CY). */
static inline float bg_sd_triangle(float px, float py, float ax, float ay, float bx, float by, float cx, float cy) {
    float e0x = bx - ax, e0y = by - ay;
    float e1x = cx - bx, e1y = cy - by;
    float e2x = ax - cx, e2y = ay - cy;
    float v0x = px - ax, v0y = py - ay;
    float v1x = px - bx, v1y = py - by;
    float v2x = px - cx, v2y = py - cy;

    float d0 = e0x * e0x + e0y * e0y;
    float d1 = e1x * e1x + e1y * e1y;
    float d2 = e2x * e2x + e2y * e2y;
    float t0 = d0 > 1e-8f ? clampf((v0x * e0x + v0y * e0y) / d0, 0.0f, 1.0f) : 0.0f;
    float t1 = d1 > 1e-8f ? clampf((v1x * e1x + v1y * e1y) / d1, 0.0f, 1.0f) : 0.0f;
    float t2 = d2 > 1e-8f ? clampf((v2x * e2x + v2y * e2y) / d2, 0.0f, 1.0f) : 0.0f;

    float pq0x = v0x - e0x * t0, pq0y = v0y - e0y * t0;
    float pq1x = v1x - e1x * t1, pq1y = v1y - e1y * t1;
    float pq2x = v2x - e2x * t2, pq2y = v2y - e2y * t2;

    float dist2 = fminf(pq0x * pq0x + pq0y * pq0y, fminf(pq1x * pq1x + pq1y * pq1y, pq2x * pq2x + pq2y * pq2y));

    float s = (e0x * e2y - e0y * e2x) < 0.0f ? -1.0f : 1.0f;
    float s0 = s * (v0x * e0y - v0y * e0x);
    float s1 = s * (v1x * e1y - v1y * e1x);
    float s2 = s * (v2x * e2y - v2y * e2x);
    float inside = fminf(s0, fminf(s1, s2));
    return (inside >= 0.0f ? -1.0f : 1.0f) * sqrtf(dist2);
}

/* Signed distance to a crisp two-triangle lightning bolt centered at (CX, CY)
 * scaled by S (where S=1 is ~44 px tall). */
static inline float bg_sd_bolt(float x, float y, float cx, float cy, float s) {
    float u = (x - cx) / s;
    float v = (y - cy) / s;
    /* Upper half: top-right apex -> left-middle corner -> center-right notch */
    float t1 = bg_sd_triangle(u, v, 3.0f, -21.0f, -13.0f, 2.0f, 2.5f, 2.0f);
    /* Lower half: center-left notch -> right-middle corner -> bottom-left apex */
    float t2 = bg_sd_triangle(u, v, -2.5f, -2.0f, 13.0f, -2.0f, -3.0f, 21.0f);
    return fminf(t1, t2) * s;
}

/* Draws centered 5x7 ASCII text into C at vertical center CY with pixel scale
 * SCALE (automatically stepped down if wider than C->w - 24). */
static inline void bg_draw_text(struct canvas *c, const char *text, int cy, int scale, uint32_t color, float alpha) {
    if (!text || !text[0] || alpha <= 0.002f) return;
    size_t len = strlen(text);
    while (scale > 1 && (int)len * 6 * scale - scale > c->w - 24) scale--;
    if (scale < 1) scale = 1;
    int step = 6 * scale;
    int text_w = (int)len * step - scale;
    int x0 = (c->w - text_w) / 2;
    int y0 = cy - (7 * scale) / 2;
    for (size_t i = 0; i < len; i++) {
        unsigned char ch = (unsigned char)text[i];
        if (ch < 0x20 || ch > 0x7e) ch = '?';
        const uint8_t *cols = splash_font5x7[ch - 0x20];
        int gx = x0 + (int)i * step;
        if (gx + 5 * scale <= 0 || gx >= c->w) continue;
        for (int cx = 0; cx < 5; cx++) {
            uint8_t bits = cols[cx];
            if (!bits) continue;
            for (int r = 0; r < 7; r++) {
                if (!(bits & (1u << r))) continue;
                int px0 = gx + cx * scale;
                int py0 = y0 + r * scale;
                int px1 = px0 + scale;
                int py1 = py0 + scale;
                if (px0 < 0) px0 = 0;
                if (py0 < 0) py0 = 0;
                if (px1 > c->w) px1 = c->w;
                if (py1 > c->h) py1 = c->h;
                for (int y = py0; y < py1; y++) {
                    uint32_t *row = c->px + (long)y * c->w;
                    for (int x = px0; x < px1; x++) row[x] = rgb_mix(row[x], color, alpha);
                }
            }
        }
    }
}

/* Draws a horizontal rounded hold-to-start progress capsule centered at
 * (CX, CY) with width W and height H. */
static inline void bg_draw_hold_bar(struct canvas *c, float cx, float cy, float w, float h, float progress,
                                    float alpha) {
    if (alpha <= 0.002f) return;
    float r = h * 0.5f;
    float x0 = cx - w * 0.5f + r;
    float x1 = cx + w * 0.5f - r;
    float fill_w = w * clampf(progress, 0.0f, 1.0f);
    if (fill_w > 0.0f && fill_w < h) fill_w = h;
    float fx1 = (cx - w * 0.5f) + fill_w - r;
    struct rect box = rect_of(cx - w * 0.5f - 3.0f, cy - r - 3.0f, cx + w * 0.5f + 3.0f, cy + r + 3.0f, c->w, c->h);
    for (int y = box.y0; y < box.y1; y++) {
        float py = y + 0.5f;
        uint32_t *row = c->px + (long)y * c->w;
        for (int x = box.x0; x < box.x1; x++) {
            float px = x + 0.5f;
            float cov_track = coverage(sd_capsule(px, py, x0, x1, cy, r), 1.0f);
            if (cov_track > 0.0f) row[x] = rgb_mix(row[x], RGB_TRACK, cov_track * alpha);
            if (fill_w > 0.0f) {
                float cov_fill = coverage(sd_capsule(px, py, x0, fx1, cy, r), 1.0f);
                if (cov_fill > 0.0f) {
                    float t = clampf((px - (cx - w * 0.5f)) / w, 0.0f, 1.0f);
                    row[x] = rgb_mix(row[x], bar_color(t), cov_fill * alpha);
                }
            }
        }
    }
}

/* Renders a full boot-guard frame into C on a pure black (#000000) canvas. */
static inline void bg_render_frame(struct canvas *c, const struct bg_render_params *p) {
    if (!c || !c->px || c->w <= 0 || c->h <= 0) return;
    memset(c->px, 0, (size_t)c->w * (size_t)c->h * sizeof(uint32_t));
    if (!p || p->fade_alpha <= 0.002f) return;

    float alpha = clampf(p->fade_alpha, 0.0f, 1.0f);
    float sx = (float)c->w / 640.0f;
    float sy = (float)c->h / 480.0f;
    float s = sx < sy ? sx : sy;

    float cx = (float)c->w * 0.5f;
    float cy = (float)c->h * 0.42f;
    float bw = 176.0f * s;
    float bh = 90.0f * s;
    float hx = bw * 0.5f;
    float hy = bh * 0.5f;
    float br = 14.0f * s;
    float bt = 6.0f * s;
    if (bt < 3.0f) bt = 3.0f;

    /* Positive terminal cap on the right side of the battery. */
    float nw = 11.0f * s;
    float nh = 34.0f * s;
    float ncx = cx + hx + nw * 0.5f + 2.0f * s;
    float nr = 4.0f * s;

    /* Inner fill cavity. */
    float inset = bt + 7.0f * s;
    float inner_w = bw - 2.0f * inset;
    float inner_h = bh - 2.0f * inset;
    float inner_r = 6.0f * s;
    if (inner_r > inner_h * 0.45f) inner_r = inner_h * 0.45f;
    float inner_x0 = cx - inner_w * 0.5f;

    bool is_low = (p->mode == BG_MODE_LOW_BATTERY);
    float pulse = 0.5f + 0.5f * sinf(p->anim_sec * (is_low ? 5.2f : 2.8f));

    uint32_t frame_col = BG_RGB_FRAME;
    uint32_t fill_col = BG_RGB_GREEN;
    uint32_t fill_hi = BG_RGB_GREEN_HI;
    float fill_frac = 0.0f;

    if (is_low) {
        frame_col = rgb_mix(BG_RGB_RED_DARK, BG_RGB_RED, 0.45f + 0.55f * pulse);
        fill_col = rgb_mix(BG_RGB_RED_DARK, BG_RGB_RED, 0.35f + 0.65f * pulse);
        fill_hi = BG_RGB_RED_HI;
        fill_frac = 0.09f;
    } else if (p->is_full) {
        frame_col = BG_RGB_FRAME_FULL;
        fill_col = BG_RGB_GREEN;
        fill_hi = BG_RGB_GREEN_HI;
        fill_frac = 1.0f;
    } else {
        if (p->percent >= 0) {
            fill_frac = clampf((float)p->percent / 100.0f, 0.05f, 1.0f);
            if (p->percent <= 15) {
                fill_col = BG_RGB_RED;
                fill_hi = BG_RGB_RED_HI;
            } else if (p->percent <= 35) {
                fill_col = BG_RGB_AMBER;
                fill_hi = BG_RGB_AMBER_HI;
            }
        } else {
            fill_frac = 0.25f + 0.15f * pulse;
            fill_col = BG_RGB_AMBER;
            fill_hi = BG_RGB_AMBER_HI;
        }
    }

    float fill_w = inner_w * fill_frac;
    if (fill_w < inner_r * 2.0f) fill_w = inner_r * 2.0f;
    float fill_cx = inner_x0 + fill_w * 0.5f;

    /* Shimmer wave sweeping left-to-right across the charging fill. */
    float shimmer_pos = fmodf(p->anim_sec * 0.65f, 1.4f) - 0.2f;
    float shimmer_x = inner_x0 + shimmer_pos * fill_w;
    float shimmer_half = fmaxf(18.0f * s, fill_w * 0.22f);

    struct rect box = rect_of(cx - hx - 6.0f * s, cy - hy - 6.0f * s, ncx + nw * 0.5f + 6.0f * s, cy + hy + 6.0f * s,
                              c->w, c->h);

    for (int y = box.y0; y < box.y1; y++) {
        float py = y + 0.5f;
        uint32_t *row = c->px + (long)y * c->w;
        for (int x = box.x0; x < box.x1; x++) {
            float px = x + 0.5f;
            uint32_t col = RGB_BLACK;

            /* Outer battery shell (hollow stroke) and recessed dark cavity. */
            float d_outer = bg_sd_rrect(px, py, cx, cy, hx, hy, br);
            float d_inner_cut = bg_sd_rrect(px, py, cx, cy, hx - bt, hy - bt, fmaxf(2.0f, br - bt));
            float cov_cavity = coverage(d_inner_cut, 1.0f);
            if (cov_cavity > 0.0f) col = rgb_mix(col, BG_RGB_CAVITY, cov_cavity);

            float d_shell = fmaxf(d_outer, -d_inner_cut);
            float cov_shell = coverage(d_shell, 1.0f);
            if (cov_shell > 0.0f) col = rgb_mix(col, frame_col, cov_shell);

            /* Positive terminal nub. */
            float d_nub = bg_sd_rrect(px, py, ncx, cy, nw * 0.5f, nh * 0.5f, nr);
            float cov_nub = coverage(d_nub, 1.0f);
            if (cov_nub > 0.0f) col = rgb_mix(col, frame_col, cov_nub);

            /* Charge fill bar clipped inside the inner cavity. */
            float d_cav = bg_sd_rrect(px, py, cx, cy, inner_w * 0.5f, inner_h * 0.5f, inner_r);
            float d_fill = fmaxf(d_cav, bg_sd_rrect(px, py, fill_cx, cy, fill_w * 0.5f, inner_h * 0.5f, inner_r));
            float cov_fill = coverage(d_fill, 1.0f);
            if (cov_fill > 0.0f) {
                uint32_t fc = fill_col;
                if (!is_low && !p->is_full) {
                    float dx = fabsf(px - shimmer_x);
                    if (dx < shimmer_half) {
                        float sh = 1.0f - dx / shimmer_half;
                        fc = rgb_mix(fill_col, fill_hi, sh * sh * 0.45f);
                    }
                }
                col = rgb_mix(col, fc, cov_fill);
            }

            /* Center glyph inside battery: exclamation for low-battery, bolt while charging. */
            if (is_low) {
                float d_stem = sd_line_round(px, py, cx, cy - 16.0f * s, cx, cy + 4.0f * s, 3.6f * s);
                float d_dot = sqrtf((px - cx) * (px - cx) + (py - (cy + 15.0f * s)) * (py - (cy + 15.0f * s))) -
                              3.8f * s;
                float d_excl = fminf(d_stem, d_dot);
                float cov_excl = coverage(d_excl, 1.0f);
                if (cov_excl > 0.0f) {
                    uint32_t ec = rgb_mix(BG_RGB_RED, BG_RGB_RED_HI, 0.3f + 0.5f * pulse);
                    col = rgb_mix(col, ec, cov_excl);
                }
            } else if (!p->is_full) {
                float d_bolt = bg_sd_bolt(px, py, cx, cy, 1.05f * s);
                float cov_outline = coverage(d_bolt - 2.2f * s, 1.0f);
                if (cov_outline > 0.0f) col = rgb_mix(col, BG_RGB_BOLT_OUTLINE, cov_outline * 0.72f);
                float cov_bolt = coverage(d_bolt, 1.0f);
                if (cov_bolt > 0.0f) col = rgb_mix(col, RGB_WHITE, cov_bolt);
            }

            if (col != RGB_BLACK) row[x] = rgb_mix(RGB_BLACK, col, alpha);
        }
    }

    int primary_y = (int)lroundf(cy + hy + 40.0f * s);
    int secondary_y = (int)lroundf(cy + hy + 78.0f * s);
    int hint_y = (int)lroundf((float)c->h * 0.84f);

    int big_scale = (int)lroundf(3.2f * s);
    if (big_scale < 2) big_scale = 2;
    if (big_scale > 6) big_scale = 6;
    int sub_scale = (int)lroundf(1.8f * s);
    if (sub_scale < 1) sub_scale = 1;
    if (sub_scale > 4) sub_scale = 4;

    if (is_low) {
        bg_draw_text(c, "LOW BATTERY", primary_y, big_scale > 3 ? big_scale - 1 : big_scale, BG_RGB_RED_HI, alpha);
        bg_draw_text(c, "CONNECT CHARGER", secondary_y, sub_scale, BG_RGB_SUBTEXT, alpha);
    } else {
        char pct_buf[24];
        if (p->percent >= 0) {
            snprintf(pct_buf, sizeof pct_buf, "%d%%", p->percent);
        } else {
            snprintf(pct_buf, sizeof pct_buf, "CHARGING");
        }
        bg_draw_text(c, pct_buf, primary_y, big_scale, BG_RGB_TEXT, alpha);

        if (p->hold_progress > 0.001f) {
            bg_draw_text(c, "STARTING...", hint_y - (int)lroundf(20.0f * s), sub_scale, BG_RGB_TEXT, alpha);
            bg_draw_hold_bar(c, cx, (float)hint_y + 4.0f * s, 210.0f * s, fmaxf(5.0f, 6.0f * s), p->hold_progress,
                             alpha);
        } else {
            if (p->is_full) {
                bg_draw_text(c, "FULLY CHARGED", secondary_y, sub_scale, BG_RGB_GREEN_HI, alpha);
            }
            bg_draw_text(c, "HOLD POWER TO START", hint_y, sub_scale, BG_RGB_HINT, alpha);
        }
    }
}

#endif
