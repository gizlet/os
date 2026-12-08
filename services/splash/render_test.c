/* Packing pixels for the framebuffer, layouts for both panels, drawing and
 * damage (render.h). */
#include <stdio.h>
#include <stdlib.h>

#include "render.h"

static int failures;

#define CHECK(cond)                                                                                                    \
    do {                                                                                                               \
        if (!(cond)) {                                                                                                 \
            fprintf(stderr, "%s:%d: %s\n", __FILE__, __LINE__, #cond);                                                 \
            failures++;                                                                                                \
        }                                                                                                              \
    } while (0)

static const struct pixfmt XRGB8888 = {4, 16, 8, 8, 8, 0, 8};
static const struct pixfmt XBGR8888 = {4, 0, 8, 8, 8, 16, 8};
static const struct pixfmt RGB565 = {2, 11, 5, 5, 6, 0, 5};
static const struct pixfmt RGB888 = {3, 16, 8, 8, 8, 0, 8};

static void packing(void) {
    CHECK(pixfmt_valid(&XRGB8888) && pixfmt_valid(&XBGR8888) && pixfmt_valid(&RGB565) && pixfmt_valid(&RGB888));
    CHECK(pixfmt_pack(&XRGB8888, 0xffd23a) == 0xffd23a);
    CHECK(pixfmt_pack(&XBGR8888, 0xffd23a) == 0x3ad2ff);
    CHECK(pixfmt_pack(&RGB565, 0xffffff) == 0xffff);
    CHECK(pixfmt_pack(&RGB565, 0xff0000) == 0xf800);
    CHECK(pixfmt_pack(&RGB565, 0x00ff00) == 0x07e0);
    CHECK(pixfmt_pack(&RGB565, 0x0000ff) == 0x001f);
    CHECK(pixfmt_pack(&RGB565, 0x2b45ff) == ((0x2b >> 3) << 11 | (0x45 >> 2) << 5 | 0x1f));
    struct pixfmt bad = {4, 28, 8, 8, 8, 0, 8};
    CHECK(!pixfmt_valid(&bad));
    struct pixfmt eight = {1, 5, 3, 2, 3, 0, 2};
    CHECK(!pixfmt_valid(&eight));
}

/* Copies a canvas to framebuffers with padded rows and guard bytes around them. */
static void copying(const struct pixfmt *format) {
    enum { W = 7, H = 5, PAD = 6, GUARD = 64 };
    uint32_t px[W * H];
    for (int i = 0; i < W * H; i++)
        px[i] = 0x102030u + (uint32_t)i;
    struct canvas c = {px, W, H};
    long stride = W * format->bytes + PAD;
    size_t size = (size_t)stride * H;
    uint8_t *memory = malloc(size + 2 * GUARD);
    memset(memory, 0xAB, size + 2 * GUARD);
    uint8_t *fb = memory + GUARD;
    /* A rectangle far larger than both is cut to them. */
    struct rect huge = {-100, -100, 1000, 1000};
    blit(format, &c, huge, fb, W, H, stride);
    for (int i = 0; i < GUARD; i++)
        CHECK(memory[i] == 0xAB && memory[GUARD + size + i] == 0xAB);
    for (int y = 0; y < H; y++) {
        for (int x = 0; x < W; x++) {
            uint32_t v = 0;
            memcpy(&v, fb + y * stride + x * format->bytes, (size_t)format->bytes);
            CHECK(v == pixfmt_pack(format, px[y * W + x]));
        }
        for (int i = W * format->bytes; i < stride; i++)
            CHECK(fb[y * stride + i] == 0xAB);
    }
    /* A framebuffer smaller than the canvas gets only what fits. */
    memset(memory, 0xAB, size + 2 * GUARD);
    blit(format, &c, huge, fb, 3, 2, stride);
    CHECK(fb[3 * format->bytes] == 0xAB && fb[2 * stride] == 0xAB);
    uint32_t v = 0;
    memcpy(&v, fb + stride + 2 * format->bytes, (size_t)format->bytes);
    CHECK(v == pixfmt_pack(format, px[W + 2]));
    /* An empty or outside rectangle writes nothing. */
    memset(memory, 0xAB, size + 2 * GUARD);
    struct rect outside = {W, 0, W + 4, H};
    blit(format, &c, outside, fb, W, H, stride);
    struct rect empty = {3, 3, 3, 4};
    blit(format, &c, empty, fb, W, H, stride);
    for (size_t i = 0; i < size + 2 * GUARD; i++)
        CHECK(memory[i] == 0xAB);
    free(memory);
}

static bool inside(struct rect r, int w, int h) { return !rect_empty(r) && r.x0 >= 0 && r.y0 >= 0 && r.x1 <= w && r.y1 <= h; }

static void layouts(void) {
    struct layout l;
    layout_init(&l, 640, 480);
    CHECK(l.k == 1 && l.gw == 8 && l.gh == 16 && l.line_h == 24);
    CHECK(l.mark_scale == 4.0f);
    CHECK(l.term_w == 416 && l.bar_w == 416 && l.bar_h == 4 && l.term_x == 112);
    layout_init(&l, 1024, 768);
    CHECK(l.k == 2 && l.gw == 16 && l.gh == 32 && l.line_h == 40);
    CHECK(fabsf(l.mark_scale - 6.4f) < 1e-4f);
    CHECK(l.term_w == 704 && l.bar_w == 704 && l.bar_h == 6);
    const int sizes[][2] = {{640, 480}, {1024, 768}, {800, 600}, {720, 720}, {480, 320}, {1920, 1080}};
    for (size_t i = 0; i < sizeof(sizes) / sizeof(sizes[0]); i++) {
        int w = sizes[i][0], h = sizes[i][1];
        layout_init(&l, w, h);
        CHECK(inside(l.mark_box, w, h) && inside(l.footer_box, w, h) && inside(l.glow_box, w, h));
        for (int r = 0; r < TL_VISIBLE; r++)
            CHECK(inside(l.row_box[r], w, h));
        /* The stream, the bar and the wordmark stack without overlapping. */
        CHECK(l.mark_box.y1 <= l.row_box[0].y0);
        CHECK(l.row_box[TL_VISIBLE - 1].y1 <= l.footer_box.y0);
        CHECK(l.term_x >= 0 && l.term_x + l.term_w <= w);
        /* The longest line and [OK] fit. */
        char text[ROW_MAX];
        uint32_t colors[ROW_MAX];
        int longest = 0;
        for (int s = 0; s < TL_SCRIPT_LINES; s++) {
            int n = row_text(&tl_script[s], "1024x768@60", text, colors);
            longest = n > longest ? n : longest;
        }
        CHECK((longest + 5) * l.gw <= l.term_w);
    }
}

static uint32_t at(const struct canvas *c, float x, float y) { return c->px[(int)y * c->w + (int)x]; }

/* Where viewBox point (U, V) lands on the screen. */
static float sx(const struct layout *l, float u) { return l->mark_cx + (u - 33) * l->mark_scale; }
static float sy(const struct layout *l, float v) { return l->mark_cy + (v - 22) * l->mark_scale; }

static void frames(int w, int h) {
    struct layout l;
    layout_init(&l, w, h);
    struct canvas c = {calloc((size_t)w * h, sizeof(uint32_t)), w, h};
    struct rect all = {0, 0, w, h};
    struct timeline tl;
    tl_init(&tl, "640x480@60");
    struct tl_frame f;
    /* The first frame is black. */
    tl_frame_at(&tl, 0, &f);
    paint(&l, &f, tl.mode, &c, all);
    for (int i = 0; i < w * h; i++)
        CHECK(c.px[i] == 0);
    /* Beat 2: the mark is drawn, the corners are the canvas colour. */
    for (double t = 0; t < 1.2; t += 1.0 / 60)
        tl_advance(&tl, t);
    tl_frame_at(&tl, 1.2, &f);
    paint(&l, &f, tl.mode, &c, all);
    CHECK(at(&c, 0, 0) == RGB_CANVAS && at(&c, w - 1, h - 1) == RGB_CANVAS);
    CHECK(at(&c, sx(&l, 21.4f), sy(&l, 18)) == RGB_SUN);
    CHECK(at(&c, sx(&l, 32.6f), sy(&l, 20)) == RGB_SUN);
    CHECK(at(&c, sx(&l, 24), sy(&l, 31.3f)) == RGB_SUN);
    CHECK(at(&c, sx(&l, 27), sy(&l, 18)) != RGB_SUN);
    CHECK(at(&c, sx(&l, 41.5f), sy(&l, 31.5f)) == RGB_WHITE || f.cursor_alpha < 1);
    /* The glow is blue beside the mark and gone past its edge. */
    uint32_t beside = at(&c, l.glow_cx - 80 * l.s, l.glow_cy);
    CHECK((beside & 0xff) > (RGB_CANVAS & 0xff) + 8);
    CHECK(at(&c, l.glow_cx - l.glow_r1 - 2, l.glow_cy) == RGB_CANVAS);
    /* Text in the stream: some pixel of the first row is not the background. */
    int lit = 0;
    for (int y = l.row_box[0].y0; y < l.row_box[0].y1; y++)
        for (int x = l.row_box[0].x0; x < l.row_box[0].x1; x++)
            lit += c.px[y * w + x] != background_at(&l, x, y, f.glow);
    CHECK(lit > 50);
    /* Repainting only a damaged rectangle gives the same pixels as a full repaint. */
    struct timeline tl2 = tl;
    struct tl_frame next;
    tl_advance(&tl2, 1.25);
    tl_frame_at(&tl2, 1.25, &next);
    struct rect rects[DAMAGE_RECTS];
    int n = damage_rects(&l, frame_damage(&l, &f, &next, tl.mode), rects);
    CHECK(n >= 1);
    for (int i = 0; i < n; i++)
        paint(&l, &next, tl.mode, &c, rects[i]);
    uint32_t *full = calloc((size_t)w * h, sizeof(uint32_t));
    struct canvas reference = {full, w, h};
    paint(&l, &next, tl.mode, &reference, all);
    CHECK(memcmp(full, c.px, (size_t)w * h * sizeof(uint32_t)) == 0);
    /* The end of Beat 3 is black again. */
    tl_finish(&tl2, 1.3);
    tl_advance(&tl2, 1.3 + TL_FINISH);
    tl_frame_at(&tl2, 1.3 + TL_FINISH, &next);
    CHECK(next.done);
    paint(&l, &next, tl.mode, &c, all);
    for (int i = 0; i < w * h; i++)
        CHECK(c.px[i] == 0);
    free(full);
    free(c.px);
}

static void damage(void) {
    struct layout l;
    layout_init(&l, 640, 480);
    struct timeline tl;
    tl_init(&tl, "640x480@60");
    for (double t = 0; t < 3; t += 1.0 / 60)
        tl_advance(&tl, t);
    struct tl_frame a, b;
    tl_frame_at(&tl, 3, &a);
    b = a;
    CHECK(frame_damage(&l, NULL, &a, tl.mode) == DAMAGE_ALL);
    CHECK(frame_damage(&l, &a, &b, tl.mode) == 0);
    b.progress = a.progress + 0.1f;
    CHECK(frame_damage(&l, &a, &b, tl.mode) == DAMAGE_FOOTER);
    b = a;
    b.cursor_alpha = 0.28f;
    CHECK(frame_damage(&l, &a, &b, tl.mode) == DAMAGE_MARK);
    b = a;
    b.master = 0.5f;
    CHECK(frame_damage(&l, &a, &b, tl.mode) == DAMAGE_ALL);
    b = a;
    b.glow = 0.5f;
    CHECK(frame_damage(&l, &a, &b, tl.mode) == DAMAGE_GLOW);
    b = a;
    b.row[3].typed = b.row[3].typed < 0 ? 0 : -1;
    CHECK(frame_damage(&l, &a, &b, tl.mode) == DAMAGE_ROW(3));
    struct rect rects[DAMAGE_RECTS];
    CHECK(damage_rects(&l, DAMAGE_MARK | DAMAGE_ROW(1) | DAMAGE_FOOTER | DAMAGE_GLOW, rects) == 4);
    CHECK(damage_rects(&l, DAMAGE_ALL | DAMAGE_MARK, rects) == 1 && rects[0].x1 == 640 && rects[0].y1 == 480);
}

static void rows(void) {
    char text[ROW_MAX];
    uint32_t colors[ROW_MAX];
    int n = row_text(&tl_script[1], "640x480@60", text, colors);
    CHECK(!strcmp(text, "init   rk3326.vop2      640x480@60") && n == (int)strlen(text));
    CHECK(colors[0] == RGB_COBALT_BRIGHT && colors[7] == RGB_INK && colors[n - 1] == RGB_SUN);
    n = row_text(&tl_script[2], "", text, colors);
    CHECK(!strcmp(text, "load   panfrost.gles3   mali-g31") && colors[n - 1] == RGB_ARG);
    n = row_text(&tl_ready, "", text, colors);
    CHECK(!strcmp(text, "ready  g_ -> launcher") && colors[0] == RGB_SUN && colors[n - 1] == RGB_WHITE);
    /* Characters outside the font draw as '?', within the clip only. */
    uint32_t px[64 * 32] = {0};
    struct canvas c = {px, 64, 32};
    struct rect clip = {0, 0, 8, 16};
    draw_text(&c, clip, 0, 0, 1, "\x01\x7f", 2, RGB_WHITE, 1);
    int lit = 0, outside = 0;
    for (int y = 0; y < 32; y++) {
        for (int x = 0; x < 64; x++) {
            if (x < 8 && y < 16)
                lit += px[y * 64 + x] != 0;
            else
                outside += px[y * 64 + x] != 0;
        }
    }
    CHECK(lit > 0 && outside == 0);
}

int main(void) {
    packing();
    copying(&XRGB8888);
    copying(&XBGR8888);
    copying(&RGB565);
    copying(&RGB888);
    layouts();
    frames(640, 480);
    frames(1024, 768);
    damage();
    rows();
    if (failures) {
        fprintf(stderr, "%d checks failed\n", failures);
        return 1;
    }
    puts("render: all checks passed");
    return 0;
}
