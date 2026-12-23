/* Packing pixels for the framebuffer, layouts for both panels, aurora
 * backdrop, SDF drawing and damage (render.h). */
#include <stdio.h>
#include <stdlib.h>

#include "boot_guard_render.h"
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
    CHECK(pixfmt_pack(&RGB565, 0x2b56ff) == ((0x2b >> 3) << 11 | (0x56 >> 2) << 5 | 0x1f));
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
    CHECK(fabsf(l.mark_scale - 4.8f) < 1e-4f);
    CHECK(l.bar_w == 248 && l.bar_h == 4);
    layout_init(&l, 1024, 768);
    CHECK(fabsf(l.mark_scale - 7.68f) < 1e-3f);
    CHECK(l.bar_w == 397 && l.bar_h == 6);
    const int sizes[][2] = {{640, 480}, {1024, 768}, {800, 600}, {720, 720}, {480, 320}, {1920, 1080}};
    for (size_t i = 0; i < sizeof(sizes) / sizeof(sizes[0]); i++) {
        int w = sizes[i][0], h = sizes[i][1];
        layout_init(&l, w, h);
        CHECK(inside(l.mark_box, w, h) && inside(l.word_box, w, h) && inside(l.bar_box, w, h) && inside(l.status_box, w, h));
        /* The mark, the wordmark, the bar and the status line stack without overlapping. */
        CHECK(l.mark_box.y1 <= l.word_box.y0);
        CHECK(l.word_box.y1 <= l.bar_box.y0);
        CHECK(l.bar_box.y1 <= l.status_box.y0);
        CHECK(l.bar_x >= 0 && l.bar_x + l.bar_w <= w);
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
    struct canvas bg = {calloc((size_t)w * h, sizeof(uint32_t)), w, h};
    backdrop_fill(&l, &bg);
    struct rect all = {0, 0, w, h};
    struct timeline tl;
    tl_init(&tl, "640x480@60");
    struct tl_frame f;

    /* The first frame is black. */
    tl_frame_at(&tl, 0, &f);
    paint(&l, &bg, &f, &c, all);
    for (int i = 0; i < w * h; i++)
        CHECK(c.px[i] == 0);

    /* Beat 2 (t = 1.60, outside sheen sweep): mark drawn, aurora active, wordmark & bar lit. */
    for (double t = 0; t < 1.6; t += 1.0 / 60)
        tl_advance(&tl, t);
    tl_frame_at(&tl, 1.6, &f);
    CHECK(f.sheen < -1.0f);
    paint(&l, &bg, &f, &c, all);
    CHECK(at(&c, sx(&l, 21.4f), sy(&l, 18)) == RGB_SUN);
    CHECK(at(&c, sx(&l, 32.6f), sy(&l, 20)) == RGB_SUN);
    CHECK(at(&c, sx(&l, 24), sy(&l, 31.3f)) == RGB_SUN);
    CHECK(at(&c, sx(&l, 27), sy(&l, 18)) != RGB_SUN);

    /* The aurora backdrop illuminates the area beside the mark above the dark corner. */
    uint32_t corner = at(&c, 2, h - 2);
    uint32_t beside = at(&c, l.mark_cx - 110 * l.s, l.mark_cy);
    CHECK((beside & 0xff) > (corner & 0xff) + 20);

    /* Geometric SDF wordmark has lit pixels inside word_box. */
    int word_lit = 0;
    for (int y = l.word_box.y0; y < l.word_box.y1; y++)
        for (int x = l.word_box.x0; x < l.word_box.x1; x++)
            word_lit += c.px[y * w + x] != bg.px[y * w + x];
    CHECK(word_lit > 80);

    /* Repainting only damaged rectangles gives the exact same pixels as a full repaint. */
    struct timeline tl2 = tl;
    struct tl_frame next;
    tl_advance(&tl2, 1.65);
    tl_frame_at(&tl2, 1.65, &next);
    struct rect rects[DAMAGE_RECTS];
    int n = damage_rects(&l, frame_damage(&l, &f, &next), rects);
    CHECK(n >= 1);
    for (int i = 0; i < n; i++)
        paint(&l, &bg, &next, &c, rects[i]);
    uint32_t *full = calloc((size_t)w * h, sizeof(uint32_t));
    struct canvas reference = {full, w, h};
    paint(&l, &bg, &next, &reference, all);
    CHECK(memcmp(full, c.px, (size_t)w * h * sizeof(uint32_t)) == 0);

    /* During a specular sheen sweep, mark pixels brighten above RGB_SUN. */
    tl_frame_at(&tl2, TL_SHEEN_START + TL_SHEEN_DUR * 0.45, &next);
    CHECK(next.sheen > -0.5f && next.sheen < 1.5f);
    paint(&l, &bg, &next, &reference, all);
    int brightened = 0;
    for (int y = l.mark_box.y0; y < l.mark_box.y1; y++)
        for (int x = l.mark_box.x0; x < l.mark_box.x1; x++)
            if ((reference.px[y * w + x] & 0xff) > (RGB_SUN & 0xff) + 40 &&
                ((reference.px[y * w + x] >> 16) & 0xff) >= 0xf8)
                brightened++;
    CHECK(brightened > 10);

    /* The end of Beat 3 is black again. */
    tl_finish(&tl2, 1.7);
    tl_advance(&tl2, 1.7 + TL_FINISH);
    tl_frame_at(&tl2, 1.7 + TL_FINISH, &next);
    CHECK(next.done);
    paint(&l, &bg, &next, &c, all);
    for (int i = 0; i < w * h; i++)
        CHECK(c.px[i] == 0);

    free(full);
    free(bg.px);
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
    CHECK(frame_damage(&l, NULL, &a) == DAMAGE_ALL);
    CHECK(frame_damage(&l, &a, &b) == 0);
    b.progress = a.progress + 0.1f;
    CHECK(frame_damage(&l, &a, &b) == DAMAGE_BAR);
    b = a;
    b.cursor_alpha = 0.75f;
    CHECK(frame_damage(&l, &a, &b) == DAMAGE_MARK);
    b = a;
    b.sheen = 0.4f;
    CHECK(frame_damage(&l, &a, &b) == DAMAGE_MARK);
    b = a;
    b.word_alpha = 0.5f;
    CHECK(frame_damage(&l, &a, &b) == DAMAGE_WORD);
    b = a;
    b.master = 0.5f;
    CHECK(frame_damage(&l, &a, &b) == DAMAGE_ALL);
    b = a;
    b.glow = 0.5f;
    CHECK(frame_damage(&l, &a, &b) == DAMAGE_ALL);
    b = a;
    strcpy(b.status, "Formatting GIZLETDATA...");
    CHECK(frame_damage(&l, &a, &b) == DAMAGE_STATUS);
    struct rect rects[DAMAGE_RECTS];
    CHECK(damage_rects(&l, DAMAGE_MARK | DAMAGE_WORD | DAMAGE_BAR, rects) == 3);
    CHECK(damage_rects(&l, DAMAGE_MARK | DAMAGE_WORD | DAMAGE_BAR | DAMAGE_STATUS, rects) == 4);
    CHECK(damage_rects(&l, DAMAGE_ALL | DAMAGE_MARK, rects) == 1 && rects[0].x1 == 640 && rects[0].y1 == 480);
}

static void status_rendering(void) {
    struct layout l;
    layout_init(&l, 640, 480);
    struct canvas c = {calloc(640 * 480, sizeof(uint32_t)), 640, 480};
    struct canvas bg = {calloc(640 * 480, sizeof(uint32_t)), 640, 480};
    backdrop_fill(&l, &bg);
    struct rect all = {0, 0, 640, 480};
    struct timeline tl;
    tl_init(&tl, "640x480@60");
    tl_set_status(&tl, "Upgrading storage (4.0 GiB)...", 1.6);
    struct tl_frame f;
    tl_frame_at(&tl, 1.6, &f);
    paint(&l, &bg, &f, &c, all);
    int lit = 0;
    for (int y = l.status_box.y0; y < l.status_box.y1; y++)
        for (int x = l.status_box.x0; x < l.status_box.x1; x++)
            lit += c.px[y * 640 + x] != bg.px[y * 640 + x];
    CHECK(lit > 100);
    free(bg.px);
    free(c.px);
}

static void wordmark_glyphs(void) {
    const char *chars = "GIZLETOS";
    for (int i = 0; chars[i]; i++) {
        int inside_px = 0;
        for (int y = -20; y <= 20; y++)
            for (int x = -20; x <= 20; x++)
                if (sd_glyph(chars[i], x / 32.0f, y / 32.0f) <= 0.0f)
                    inside_px++;
        CHECK(inside_px > 40 && inside_px < 900);
    }
}

static void boot_guard_rendering(void) {
    const int sizes[][2] = {{640, 480}, {720, 720}, {1024, 768}, {480, 320}};
    for (size_t i = 0; i < sizeof(sizes) / sizeof(sizes[0]); i++) {
        int w = sizes[i][0], h = sizes[i][1];
        struct canvas c = {calloc((size_t)w * (size_t)h, sizeof(uint32_t)), w, h};

        /* Zero fade renders pure black. */
        struct bg_render_params zero = {
            .mode = BG_MODE_CHARGING, .percent = 50, .fade_alpha = 0.0f, .anim_sec = 1.0f,
        };
        bg_render_frame(&c, &zero);
        for (int k = 0; k < w * h; k++) CHECK(c.px[k] == 0);

        /* Charging at 60%: pure black corners, green fill pixels, white lightning bolt at center. */
        struct bg_render_params chg = {
            .mode = BG_MODE_CHARGING, .percent = 60, .is_full = false, .fade_alpha = 1.0f, .anim_sec = 0.8f,
        };
        bg_render_frame(&c, &chg);
        CHECK(c.px[0] == 0 && c.px[w - 1] == 0 && c.px[(h - 1) * w] == 0 && c.px[h * w - 1] == 0);
        int green_px = 0, white_px = 0;
        for (int k = 0; k < w * h; k++) {
            uint32_t px = c.px[k];
            int r = (px >> 16) & 0xff, g = (px >> 8) & 0xff, b = px & 0xff;
            if (g > 180 && g > r + 40) green_px++;
            if (r > 235 && g > 235 && b > 235) white_px++;
        }
        CHECK(green_px > 200);
        CHECK(white_px > 30);

        /* Charging with unreadable capacity (-1) and power hold progress bar renders cleanly. */
        struct bg_render_params hold = {
            .mode = BG_MODE_CHARGING, .percent = -1, .fade_alpha = 1.0f, .hold_progress = 0.65f, .anim_sec = 0.5f,
        };
        bg_render_frame(&c, &hold);
        CHECK(c.px[0] == 0);
        int lit_bottom = 0;
        for (int y = (h * 3) / 4; y < h; y++)
            for (int x = 0; x < w; x++) lit_bottom += c.px[y * w + x] != 0;
        CHECK(lit_bottom > 100);

        /* Full charging: green frame + text, no error. */
        struct bg_render_params full = {
            .mode = BG_MODE_CHARGING, .percent = 100, .is_full = true, .fade_alpha = 1.0f, .anim_sec = 1.5f,
        };
        bg_render_frame(&c, &full);
        CHECK(c.px[0] == 0);

        /* Low-battery warning: red pixels, pure black corners. */
        struct bg_render_params low = {
            .mode = BG_MODE_LOW_BATTERY, .percent = 2, .fade_alpha = 1.0f, .anim_sec = 0.3f,
        };
        bg_render_frame(&c, &low);
        CHECK(c.px[0] == 0 && c.px[h * w - 1] == 0);
        int red_px = 0;
        for (int k = 0; k < w * h; k++) {
            uint32_t px = c.px[k];
            int r = (px >> 16) & 0xff, g = (px >> 8) & 0xff, b = px & 0xff;
            if (r > 150 && r > g + 40 && r > b + 40) red_px++;
        }
        CHECK(red_px > 200);

        free(c.px);
    }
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
    status_rendering();
    wordmark_glyphs();
    boot_guard_rendering();
    if (failures) {
        fprintf(stderr, "%d checks failed\n", failures);
        return 1;
    }
    puts("render: all checks passed");
    return 0;
}
