#!/usr/bin/env bash
# Verifies both SDL2 2.32.10 and SDL3 3.4.22 KMSDRM patch series:
# 1. Each version's opaque-scanout + lazy-cursor patches apply cleanly with --fuzz=0.
# 2. Both patched src/events/SDL_mouse.c files guard MoveCursor against SDL_TOUCH_MOUSEID.
# 3. The actual patched SDL_kmsdrmvideo.h + SDL_kmsdrmmouse.c for BOTH SDL2 and SDL3
#    compile cleanly on the host C compiler (-Wall -Wextra -Werror) against mocked
#    DRM/GBM/SDL stubs and pass all lazy-cursor state-machine and ioctl-order assertions.
#
# Usage:
#   sdl_kmsdrm_cursor_test.sh \
#     SDL2_TAR SDL2_FB_PATCH SDL2_CURSOR_PATCH \
#     SDL3_TAR SDL3_FB_PATCH SDL3_CURSOR_PATCH
set -euo pipefail

sdl2_tar=$1
sdl2_fb_patch=$2
sdl2_cursor_patch=$3
sdl3_tar=$4
sdl3_fb_patch=$5
sdl3_cursor_patch=$6

work=$(mktemp -d "${TMPDIR:-/tmp}/sdl-kmsdrm-cursor-test.XXXXXX")
trap 'rm -rf "$work"' EXIT

apply_series() {
    local name=$1 archive=$2 fb_patch=$3 cursor_patch=$4
    local top
    top=$(tar -tzf "$archive" | sed -n 1p)
    top=${top%%/*}
    mkdir -p "$work/$name"
    tar -xzf "$archive" -C "$work/$name" --strip-components=1 \
        "$top/src/video/kmsdrm/SDL_kmsdrmvideo.c" \
        "$top/src/video/kmsdrm/SDL_kmsdrmvideo.h" \
        "$top/src/video/kmsdrm/SDL_kmsdrmmouse.c" \
        "$top/src/video/kmsdrm/SDL_kmsdrmmouse.h" \
        "$top/src/events/SDL_mouse.c" \
        "$top/src/events/SDL_mouse_c.h" \
        "$top/src/core/linux/SDL_evdev.c"
    for p in "$fb_patch" "$cursor_patch"; do
        if ! patch --batch --fuzz=0 -p1 -d "$work/$name" < "$p" > "$work/$name/patch.log" 2>&1; then
            cat "$work/$name/patch.log" >&2
            echo "FAIL: $p did not apply to $archive with --fuzz=0" >&2
            exit 1
        fi
    done
}

apply_series sdl2 "$sdl2_tar" "$sdl2_fb_patch" "$sdl2_cursor_patch"
apply_series sdl3 "$sdl3_tar" "$sdl3_fb_patch" "$sdl3_cursor_patch"
echo "PASS: SDL2 and SDL3 patch series apply cleanly with --fuzz=0"

# Verify touch-synthesized mouse events never invoke MoveCursor in either SDL2 or SDL3.
grep -q 'if (mouseID != SDL_TOUCH_MOUSEID && mouse->cursor_shown && !mouse->relative_mode &&' \
    "$work/sdl2/src/events/SDL_mouse.c" || {
    echo "FAIL: patched SDL2 SDL_mouse.c missing SDL_TOUCH_MOUSEID guard on MoveCursor" >&2
    exit 1
}
grep -q 'if (mouseID != SDL_TOUCH_MOUSEID && mouse->cursor_visible && !mouse->relative_mode &&' \
    "$work/sdl3/src/events/SDL_mouse.c" || {
    echo "FAIL: patched SDL3 SDL_mouse.c missing SDL_TOUCH_MOUSEID guard on MoveCursor" >&2
    exit 1
}
echo "PASS: SDL2 and SDL3 SDL_mouse.c guard MoveCursor against SDL_TOUCH_MOUSEID"

# Verify evdev records physical pointer activity independently of cursor
# visibility / relative mode (both relative and absolute mouse paths).
[ "$(grep -c 'mouse->pointer_active = SDL_TRUE;' "$work/sdl2/src/core/linux/SDL_evdev.c")" -eq 2 ] || {
    echo "FAIL: patched SDL2 SDL_evdev.c must set mouse->pointer_active in both mouse motion paths" >&2
    exit 1
}
[ "$(grep -c 'mouse->pointer_active = true;' "$work/sdl3/src/core/linux/SDL_evdev.c")" -eq 2 ] || {
    echo "FAIL: patched SDL3 SDL_evdev.c must set mouse->pointer_active in both mouse motion paths" >&2
    exit 1
}
grep -q 'SDL_bool pointer_active;' "$work/sdl2/src/events/SDL_mouse_c.h" || {
    echo "FAIL: patched SDL2 SDL_mouse_c.h missing pointer_active field" >&2
    exit 1
}
grep -q 'bool pointer_active;' "$work/sdl3/src/events/SDL_mouse_c.h" || {
    echo "FAIL: patched SDL3 SDL_mouse_c.h missing pointer_active field" >&2
    exit 1
}
echo "PASS: SDL2 and SDL3 SDL_evdev.c record physical pointer_active across relative/hidden modes"

# Minimal fake system DRM/GBM/EGL headers so the real patched SDL_kmsdrmvideo.h
# and SDL_kmsdrmmouse.c compile hermetically on macOS and Linux without libdrm/libgbm.
mkdir -p "$work/sys_inc/EGL"
cat > "$work/sys_inc/xf86drm.h" <<'EOF'
#ifndef MOCK_XF86DRM_H
#define MOCK_XF86DRM_H
#include <stdint.h>
#endif
EOF

cat > "$work/sys_inc/xf86drmMode.h" <<'EOF'
#ifndef MOCK_XF86DRMMODE_H
#define MOCK_XF86DRMMODE_H
#include <stdint.h>
#define DRM_PLANE_TYPE_CURSOR 2
typedef struct { uint32_t crtc_id; } drmModeCrtc;
typedef struct { uint32_t connector_id; } drmModeConnector;
typedef struct { uint32_t hdisplay, vdisplay; } drmModeModeInfo;
typedef struct { uint32_t plane_id; } drmModePlane;
typedef struct { uint32_t count_props; } drmModeObjectProperties;
typedef struct { uint32_t prop_id; } drmModePropertyRes;
typedef struct { int dummy; } drmModeAtomicReq;
#endif
EOF

cat > "$work/sys_inc/gbm.h" <<'EOF'
#ifndef MOCK_GBM_H
#define MOCK_GBM_H
#include <stdint.h>
struct gbm_device { int dummy; };
struct gbm_surface { int dummy; };
struct gbm_bo { uint32_t handle; uint32_t w, h, stride; };
union gbm_bo_handle { void *ptr; int32_t s32; uint32_t u32; int64_t s64; uint64_t u64; };
#endif
EOF

cat > "$work/sys_inc/EGL/egl.h" <<'EOF'
#ifndef MOCK_EGL_H
#define MOCK_EGL_H
typedef void *EGLSurface;
typedef void *EGLSyncKHR;
#endif
EOF

cat > "$work/sys_inc/EGL/eglext.h" <<'EOF'
#ifndef MOCK_EGLEXT_H
#define MOCK_EGLEXT_H
#endif
EOF

# Shared default_cursor.h & SDL_pixels_c.h stubs for both SDL2 and SDL3.
for v in sdl2 sdl3; do
    mkdir -p "$work/$v/src/events" "$work/$v/src/video/kmsdrm"
    cat > "$work/$v/src/events/default_cursor.h" <<'EOF'
#define DEFAULT_CWIDTH 8
#define DEFAULT_CHEIGHT 8
#define DEFAULT_CHOTX 0
#define DEFAULT_CHOTY 0
static const unsigned char default_cdata[8] = { 0xff, 0x81, 0x81, 0x81, 0x81, 0x81, 0x81, 0xff };
static const unsigned char default_cmask[8] = { 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff };
EOF
    cat > "$work/$v/src/video/SDL_pixels_c.h" <<'EOF'
#ifndef MOCK_SDL_PIXELS_C_H
#define MOCK_SDL_PIXELS_C_H
#endif
EOF
done

# ---------------------------------------------------------------------------
# SDL2 host behavioral test harness compiling real patched SDL_kmsdrmmouse.c
# ---------------------------------------------------------------------------
cat > "$work/sdl2/src/SDL_internal.h" <<'EOF'
#ifndef MOCK_SDL2_INTERNAL_H
#define MOCK_SDL2_INTERNAL_H
#include <stdarg.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define SDL_VIDEO_DRIVER_KMSDRM 1
#define SDL_PIXELFORMAT_ARGB8888 1
#define _THIS SDL_VideoDevice *_this

typedef enum { SDL_FALSE = 0, SDL_TRUE = 1 } SDL_bool;
typedef uint8_t Uint8;
typedef uint16_t Uint16;
typedef uint32_t Uint32;
typedef uint32_t SDL_MouseID;
typedef void *SDL_GLContext;
struct SDL_SysWMinfo;

typedef struct { Uint32 format; } SDL_PixelFormat;
typedef struct {
    int w, h, pitch;
    SDL_PixelFormat *format;
    void *pixels;
} SDL_Surface;
typedef struct { int w, h; } SDL_DisplayMode;
typedef struct SDL_Window { int id; } SDL_Window;
typedef struct SDL_VideoDisplay { void *driverdata; } SDL_VideoDisplay;
typedef struct SDL_VideoDevice { void *driverdata; } SDL_VideoDevice;
typedef struct SDL_Cursor { void *driverdata; } SDL_Cursor;

static inline void *SDL_calloc(size_t n, size_t s) { return calloc(n, s); }
static inline void *SDL_malloc(size_t s) { return malloc(s); }
static inline void SDL_free(void *p) { free(p); }
static inline void *SDL_memcpy(void *d, const void *s, size_t n) { return memcpy(d, s, n); }
static inline int SDL_OutOfMemory(void) { return -1; }
static inline int SDL_SetError(const char *fmt, ...) { (void)fmt; return -1; }
static inline int SDL_PremultiplyAlpha(int w, int h, Uint32 sf, const void *sp, int spitch,
                                       Uint32 df, void *dp, int dpitch) {
    (void)sf; (void)df;
    for (int y = 0; y < h; y++) {
        memcpy((Uint8 *)dp + (size_t)y * (size_t)dpitch,
               (const Uint8 *)sp + (size_t)y * (size_t)spitch,
               (size_t)w * 4);
    }
    return 0;
}

SDL_VideoDevice *SDL_GetVideoDevice(void);
int SDL_GetNumVideoDisplays(void);
SDL_VideoDisplay *SDL_GetDisplay(int idx);
SDL_VideoDisplay *SDL_GetDisplayForWindow(SDL_Window *window);
SDL_Cursor *SDL_CreateCursor(const Uint8 *data, const Uint8 *mask, int w, int h, int hot_x, int hot_y);
void SDL_SetDefaultCursor(SDL_Cursor *cursor);
int SDL_SendMouseMotion(SDL_Window *window, SDL_MouseID mouseID, int relative, int x, int y);
#endif
EOF

cat > "$work/sdl2/src/video/SDL_sysvideo.h" <<'EOF'
#ifndef MOCK_SDL2_SYSVIDEO_H
#define MOCK_SDL2_SYSVIDEO_H
#endif
EOF

cat > "$work/sdl2/src/events/SDL_mouse_c.h" <<'EOF'
#ifndef MOCK_SDL2_MOUSE_C_H
#define MOCK_SDL2_MOUSE_C_H
typedef struct SDL_Mouse {
    SDL_Cursor *(*CreateCursor)(SDL_Surface *surface, int hot_x, int hot_y);
    int (*ShowCursor)(SDL_Cursor *cursor);
    void (*MoveCursor)(SDL_Cursor *cursor);
    void (*FreeCursor)(SDL_Cursor *cursor);
    void (*WarpMouse)(SDL_Window *window, int x, int y);
    int (*WarpMouseGlobal)(int x, int y);
    SDL_MouseID mouseID;
    SDL_Window *focus;
    int x, y;
    SDL_Cursor *def_cursor;
    SDL_Cursor *cur_cursor;
    SDL_bool cursor_shown;
    SDL_bool pointer_active;
    SDL_bool relative_mode;
} SDL_Mouse;
SDL_Mouse *SDL_GetMouse(void);
#endif
EOF

cat > "$work/sdl2/src/video/kmsdrm/SDL_kmsdrmdyn.h" <<'EOF'
#ifndef MOCK_SDL2_KMSDRMDYN_H
#define MOCK_SDL2_KMSDRMDYN_H
int KMSDRM_gbm_device_is_format_supported(struct gbm_device *gbm, uint32_t fmt, uint32_t usage);
int KMSDRM_drmGetCap(int fd, uint64_t cap, uint64_t *val);
struct gbm_bo *KMSDRM_gbm_bo_create(struct gbm_device *gbm, uint32_t w, uint32_t h, uint32_t fmt, uint32_t flags);
void KMSDRM_gbm_bo_destroy(struct gbm_bo *bo);
uint32_t KMSDRM_gbm_bo_get_stride(struct gbm_bo *bo);
int KMSDRM_gbm_bo_write(struct gbm_bo *bo, const void *buf, size_t count);
union gbm_bo_handle KMSDRM_gbm_bo_get_handle(struct gbm_bo *bo);
int KMSDRM_drmModeSetCursor(int fd, uint32_t crtcId, uint32_t bo_handle, uint32_t w, uint32_t h);
int KMSDRM_drmModeSetCursor2(int fd, uint32_t crtcId, uint32_t bo_handle, uint32_t w, uint32_t h, int32_t hot_x, int32_t hot_y);
int KMSDRM_drmModeMoveCursor(int fd, uint32_t crtcId, int x, int y);
#endif
EOF

cat > "$work/sdl2_test.c" <<'EOF'
#include "src/video/kmsdrm/SDL_kmsdrmmouse.c"

enum OpKind { OP_SET = 1, OP_SET2 = 2, OP_MOVE = 3, OP_DESTROY_BO = 4 };
struct Op {
    enum OpKind kind;
    uint32_t handle;
    int x, y;
    int hot_x, hot_y;
};

static struct Op g_ops[128];
static int g_op_count = 0;
static uint32_t g_next_handle = 100;
static struct gbm_device g_gbm_dev;
static drmModeCrtc g_crtc = { .crtc_id = 42 };
static SDL_VideoData g_viddata;
static SDL_VideoDevice g_vdev;
static SDL_DisplayData g_dispdata;
static SDL_VideoDisplay g_display;
static SDL_Window g_window = { .id = 1 };
static SDL_Mouse g_mouse;

static void reset_ops(void) { g_op_count = 0; }
static void push_op(enum OpKind kind, uint32_t handle, int x, int y, int hx, int hy) {
    if (g_op_count >= 128) abort();
    g_ops[g_op_count++] = (struct Op){ kind, handle, x, y, hx, hy };
}

#define CHECK(cond) do { \
    if (!(cond)) { \
        fprintf(stderr, "SDL2 FAIL at line %d: %s\n", __LINE__, #cond); \
        exit(1); \
    } \
} while (0)

SDL_VideoDevice *SDL_GetVideoDevice(void) { return &g_vdev; }
int SDL_GetNumVideoDisplays(void) { return 1; }
SDL_VideoDisplay *SDL_GetDisplay(int idx) { return idx == 0 ? &g_display : NULL; }
SDL_VideoDisplay *SDL_GetDisplayForWindow(SDL_Window *window) { return window ? &g_display : NULL; }
SDL_Mouse *SDL_GetMouse(void) { return &g_mouse; }

static SDL_Cursor *make_cursor(int hot_x, int hot_y) {
    static Uint32 pixels[64];
    static SDL_PixelFormat fmt = { SDL_PIXELFORMAT_ARGB8888 };
    SDL_Surface s = { .w = 8, .h = 8, .pitch = 32, .format = &fmt, .pixels = pixels };
    return g_mouse.CreateCursor(&s, hot_x, hot_y);
}

SDL_Cursor *SDL_CreateCursor(const Uint8 *data, const Uint8 *mask, int w, int h, int hot_x, int hot_y) {
    (void)data; (void)mask; (void)w; (void)h;
    return make_cursor(hot_x, hot_y);
}

void SDL_SetDefaultCursor(SDL_Cursor *cursor) {
    g_mouse.def_cursor = cursor;
    g_mouse.cur_cursor = cursor;
}

/* Mirrors SDL_PrivateSendMouseMotion re-entering mouse->MoveCursor on warp. */
int SDL_SendMouseMotion(SDL_Window *window, SDL_MouseID mouseID, int relative, int x, int y) {
    (void)window; (void)mouseID; (void)relative;
    g_mouse.x = x;
    g_mouse.y = y;
    if (g_mouse.cursor_shown && !g_mouse.relative_mode && g_mouse.MoveCursor && g_mouse.cur_cursor) {
        g_mouse.MoveCursor(g_mouse.cur_cursor);
    }
    return 1;
}

int KMSDRM_gbm_device_is_format_supported(struct gbm_device *gbm, uint32_t fmt, uint32_t usage) {
    (void)gbm; (void)fmt; (void)usage; return 1;
}
int KMSDRM_drmGetCap(int fd, uint64_t cap, uint64_t *val) {
    (void)fd; (void)cap; *val = 64; return 0;
}
struct gbm_bo *KMSDRM_gbm_bo_create(struct gbm_device *gbm, uint32_t w, uint32_t h, uint32_t fmt, uint32_t flags) {
    (void)gbm; (void)fmt; (void)flags;
    struct gbm_bo *bo = calloc(1, sizeof(*bo));
    bo->handle = g_next_handle++;
    bo->w = w; bo->h = h; bo->stride = w * 4;
    return bo;
}
void KMSDRM_gbm_bo_destroy(struct gbm_bo *bo) {
    push_op(OP_DESTROY_BO, bo->handle, 0, 0, 0, 0);
    free(bo);
}
uint32_t KMSDRM_gbm_bo_get_stride(struct gbm_bo *bo) { return bo->stride; }
int KMSDRM_gbm_bo_write(struct gbm_bo *bo, const void *buf, size_t count) { (void)bo; (void)buf; (void)count; return 0; }
union gbm_bo_handle KMSDRM_gbm_bo_get_handle(struct gbm_bo *bo) { union gbm_bo_handle h; h.u32 = bo->handle; return h; }
int KMSDRM_drmModeSetCursor(int fd, uint32_t crtcId, uint32_t bo_handle, uint32_t w, uint32_t h) {
    (void)fd; CHECK(crtcId == 42); (void)w; (void)h;
    push_op(OP_SET, bo_handle, 0, 0, 0, 0);
    return 0;
}
int KMSDRM_drmModeSetCursor2(int fd, uint32_t crtcId, uint32_t bo_handle, uint32_t w, uint32_t h, int32_t hot_x, int32_t hot_y) {
    (void)fd; CHECK(crtcId == 42); (void)w; (void)h;
    push_op(OP_SET2, bo_handle, 0, 0, hot_x, hot_y);
    return 0;
}
int KMSDRM_drmModeMoveCursor(int fd, uint32_t crtcId, int x, int y) {
    (void)fd; CHECK(crtcId == 42);
    push_op(OP_MOVE, 0, x, y, 0, 0);
    return 0;
}

int main(void) {
    g_viddata.drm_fd = 7;
    g_viddata.gbm_dev = &g_gbm_dev;
    g_vdev.driverdata = &g_viddata;
    g_dispdata.crtc = &g_crtc;
    g_display.driverdata = &g_dispdata;
    g_mouse.cursor_shown = SDL_TRUE;

    /* 1. Startup: CreateCursorBO + InitMouse + ShowCursor(default) -> zero DRM cursor ioctls. */
    KMSDRM_CreateCursorBO(&g_display);
    KMSDRM_InitMouse(&g_vdev, &g_display);
    g_mouse.focus = &g_window;
    CHECK(g_mouse.ShowCursor(g_mouse.cur_cursor) == 0);
    CHECK(g_op_count == 0);
    CHECK(g_dispdata.cursor_activated == SDL_FALSE);
    CHECK(g_dispdata.cursor_shown == SDL_FALSE);

    /* 2. Custom cursor set before pointer activity -> still zero ioctls. */
    SDL_Cursor *custom = make_cursor(3, 5);
    g_mouse.cur_cursor = custom;
    CHECK(g_mouse.ShowCursor(custom) == 0);
    CHECK(g_op_count == 0);

    /* 3. Programmatic WarpMouse before pointer activity -> updates mouse x/y, zero ioctls, no activation. */
    CHECK(g_mouse.WarpMouseGlobal(320, 240) == 0);
    CHECK(g_mouse.x == 320 && g_mouse.y == 240);
    CHECK(g_dispdata.cursor_activated == SDL_FALSE);
    CHECK(g_dispdata.cursor_shown == SDL_FALSE);
    CHECK(g_dispdata.warping_cursor == SDL_FALSE);
    CHECK(g_op_count == 0);

    /* 4. First real pointer move -> MoveCursor(120,80) strictly BEFORE SetCursor2(3,5). */
    g_mouse.x = 120; g_mouse.y = 80;
    g_mouse.MoveCursor(custom);
    CHECK(g_dispdata.cursor_activated == SDL_TRUE);
    CHECK(g_dispdata.cursor_shown == SDL_TRUE);
    CHECK(g_op_count == 3);
    CHECK(g_ops[0].kind == OP_MOVE && g_ops[0].x == 120 && g_ops[0].y == 80);
    CHECK(g_ops[1].kind == OP_SET2 && g_ops[1].handle != 0 && g_ops[1].hot_x == 3 && g_ops[1].hot_y == 5);
    CHECK(g_ops[2].kind == OP_MOVE && g_ops[2].x == 120 && g_ops[2].y == 80);

    /* 5. Subsequent pointer move -> only MoveCursor, zero SetCursor. */
    reset_ops();
    g_mouse.x = 140; g_mouse.y = 90;
    g_mouse.MoveCursor(custom);
    CHECK(g_op_count == 1);
    CHECK(g_ops[0].kind == OP_MOVE && g_ops[0].x == 140 && g_ops[0].y == 90);

    /* 6. Cursor switch while visible -> immediately dumps new cursor. */
    reset_ops();
    g_mouse.cur_cursor = g_mouse.def_cursor;
    CHECK(g_mouse.ShowCursor(g_mouse.def_cursor) == 0);
    CHECK(g_op_count == 2);
    CHECK(g_ops[0].kind == OP_MOVE && g_ops[0].x == 140 && g_ops[0].y == 90);
    CHECK(g_ops[1].kind == OP_SET && g_ops[1].handle != 0);

    /* 7. Hide cursor + idempotent second hide -> single handle=0 SetCursor, activated stays true. */
    reset_ops();
    g_mouse.cursor_shown = SDL_FALSE;
    CHECK(g_mouse.ShowCursor(NULL) == 0);
    CHECK(g_op_count == 1 && g_ops[0].kind == OP_SET && g_ops[0].handle == 0);
    CHECK(g_dispdata.cursor_shown == SDL_FALSE);
    CHECK(g_dispdata.cursor_activated == SDL_TRUE);
    reset_ops();
    CHECK(g_mouse.ShowCursor(NULL) == 0);
    CHECK(g_op_count == 0);

    /* 8. Warp while hidden -> updates coords, zero ioctls. */
    reset_ops();
    CHECK(g_mouse.WarpMouseGlobal(300, 200) == 0);
    CHECK(g_mouse.x == 300 && g_mouse.y == 200);
    CHECK(g_op_count == 0);

    /* 9. Re-show after hide + warp -> positions at (300, 200) before SetCursor2. */
    reset_ops();
    g_mouse.cursor_shown = SDL_TRUE;
    g_mouse.cur_cursor = custom;
    CHECK(g_mouse.ShowCursor(custom) == 0);
    CHECK(g_op_count == 2);
    CHECK(g_ops[0].kind == OP_MOVE && g_ops[0].x == 300 && g_ops[0].y == 200);
    CHECK(g_ops[1].kind == OP_SET2 && g_ops[1].handle != 0);
    CHECK(g_dispdata.cursor_shown == SDL_TRUE);

    /* 10. Warp while visible -> exactly one MoveCursor (no duplicate from re-entrant MoveCursor). */
    reset_ops();
    CHECK(g_mouse.WarpMouseGlobal(50, 60) == 0);
    CHECK(g_op_count == 1 && g_ops[0].kind == OP_MOVE && g_ops[0].x == 50 && g_ops[0].y == 60);

    /* 11. DestroyCursorBO while visible -> SetCursor(0) strictly BEFORE gbm_bo_destroy; recreate re-shows. */
    reset_ops();
    KMSDRM_DestroyCursorBO(&g_vdev, &g_display);
    CHECK(g_op_count == 2);
    CHECK(g_ops[0].kind == OP_SET && g_ops[0].handle == 0);
    CHECK(g_ops[1].kind == OP_DESTROY_BO);
    CHECK(g_dispdata.cursor_shown == SDL_FALSE && g_dispdata.cursor_bo == NULL);

    reset_ops();
    KMSDRM_CreateCursorBO(&g_display);
    CHECK(g_mouse.ShowCursor(custom) == 0);
    CHECK(g_op_count == 2 && g_ops[0].kind == OP_MOVE && g_ops[1].kind == OP_SET2);
    CHECK(g_dispdata.cursor_shown == SDL_TRUE);

    /* 12. DestroyCursorBO on an unactivated display -> zero SetCursor calls, clean BO destroy. */
    KMSDRM_DestroyCursorBO(&g_vdev, &g_display);
    g_dispdata.cursor_activated = SDL_FALSE;
    g_mouse.pointer_active = SDL_FALSE;
    reset_ops();
    KMSDRM_CreateCursorBO(&g_display);
    CHECK(g_mouse.ShowCursor(custom) == 0);
    KMSDRM_DestroyCursorBO(&g_vdev, &g_display);
    CHECK(g_op_count == 1 && g_ops[0].kind == OP_DESTROY_BO);

    /* 13. Captured/hidden gameplay-to-menu WITH physical mouse motion -> cursor appears on ShowCursor. */
    KMSDRM_CreateCursorBO(&g_display);
    g_dispdata.cursor_activated = SDL_FALSE;
    g_mouse.pointer_active = SDL_FALSE;
    g_mouse.relative_mode = SDL_TRUE;
    g_mouse.cursor_shown = SDL_FALSE;
    reset_ops();
    CHECK(g_mouse.ShowCursor(NULL) == 0);
    CHECK(g_op_count == 0);
    /* Physical evdev mouse moved during captured gameplay without MoveCursor ever firing. */
    g_mouse.pointer_active = SDL_TRUE;
    /* Game exits relative mode, warps to menu center, and enables menu cursor. */
    g_mouse.relative_mode = SDL_FALSE;
    CHECK(g_mouse.WarpMouseGlobal(320, 240) == 0);
    CHECK(g_op_count == 0);
    g_mouse.cursor_shown = SDL_TRUE;
    CHECK(g_mouse.ShowCursor(custom) == 0);
    CHECK(g_dispdata.cursor_activated == SDL_TRUE && g_dispdata.cursor_shown == SDL_TRUE);
    CHECK(g_op_count == 2);
    CHECK(g_ops[0].kind == OP_MOVE && g_ops[0].x == 320 && g_ops[0].y == 240);
    CHECK(g_ops[1].kind == OP_SET2 && g_ops[1].handle != 0);

    /* 14. Captured/hidden gameplay-to-menu WITHOUT physical mouse motion -> still no cursor. */
    KMSDRM_DestroyCursorBO(&g_vdev, &g_display);
    KMSDRM_CreateCursorBO(&g_display);
    g_dispdata.cursor_activated = SDL_FALSE;
    g_mouse.pointer_active = SDL_FALSE;
    g_mouse.relative_mode = SDL_FALSE;
    g_mouse.cursor_shown = SDL_TRUE;
    reset_ops();
    CHECK(g_mouse.WarpMouseGlobal(320, 240) == 0);
    CHECK(g_mouse.ShowCursor(custom) == 0);
    CHECK(g_dispdata.cursor_activated == SDL_FALSE && g_dispdata.cursor_shown == SDL_FALSE);
    CHECK(g_op_count == 0);
    KMSDRM_DestroyCursorBO(&g_vdev, &g_display);

    g_mouse.FreeCursor(custom);
    g_mouse.FreeCursor(g_mouse.def_cursor);
    return 0;
}
EOF

cc -std=c11 -Wall -Wextra -Werror -Wno-unused-function -Wno-unused-parameter -I"$work/sys_inc" -I"$work/sdl2" \
    "$work/sdl2_test.c" -o "$work/sdl2_test"
"$work/sdl2_test"
echo "PASS: SDL2 patched SDL_kmsdrmmouse.c state-machine & ioctl-order tests (14/14)"

# ---------------------------------------------------------------------------
# SDL3 host behavioral test harness compiling real patched SDL_kmsdrmmouse.c
# ---------------------------------------------------------------------------
cat > "$work/sdl3/src/SDL_internal.h" <<'EOF'
#ifndef MOCK_SDL3_INTERNAL_H
#define MOCK_SDL3_INTERNAL_H
#include <math.h>
#include <stdarg.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define SDL_VIDEO_DRIVER_KMSDRM 1
#define SDL_PIXELFORMAT_ARGB8888 1
#define SDL_GLOBAL_MOUSE_ID 0
#define SDL_zero(x) memset(&(x), 0, sizeof(x))

typedef uint8_t Uint8;
typedef uint16_t Uint16;
typedef uint32_t Uint32;
typedef uint64_t Uint64;
typedef uint32_t SDL_MouseID;
typedef uint32_t SDL_DisplayID;
typedef uint32_t SDL_PropertiesID;
typedef int SDL_FullscreenResult;
typedef int SDL_FullscreenOp;
typedef struct {
    int w, h, pitch;
    Uint32 format;
    void *pixels;
} SDL_Surface;
typedef struct { int w, h; } SDL_DisplayMode;
typedef struct SDL_Window { int id; } SDL_Window;
typedef struct SDL_VideoDisplay { void *internal; } SDL_VideoDisplay;
typedef struct SDL_VideoDevice { void *internal; } SDL_VideoDevice;
typedef struct SDL_CursorData SDL_CursorData;
typedef struct SDL_Cursor { SDL_CursorData *internal; } SDL_Cursor;
typedef struct SDL_VideoData SDL_VideoData;
typedef struct SDL_DisplayData SDL_DisplayData;
typedef struct SDL_WindowData SDL_WindowData;
typedef struct SDL_DisplayModeData SDL_DisplayModeData;

static inline void *SDL_calloc(size_t n, size_t s) { return calloc(n, s); }
static inline void *SDL_malloc(size_t s) { return malloc(s); }
static inline void SDL_free(void *p) { free(p); }
static inline void *SDL_memcpy(void *d, const void *s, size_t n) { return memcpy(d, s, n); }
static inline float SDL_roundf(float v) { return roundf(v); }
static inline bool SDL_SetError(const char *fmt, ...) { (void)fmt; return false; }
static inline bool SDL_PremultiplyAlpha(int w, int h, Uint32 sf, const void *sp, int spitch,
                                        Uint32 df, void *dp, int dpitch, bool linear) {
    (void)sf; (void)df; (void)linear;
    for (int y = 0; y < h; y++) {
        memcpy((Uint8 *)dp + (size_t)y * (size_t)dpitch,
               (const Uint8 *)sp + (size_t)y * (size_t)spitch,
               (size_t)w * 4);
    }
    return true;
}

SDL_VideoDevice *SDL_GetVideoDevice(void);
SDL_DisplayID *SDL_GetDisplays(int *count);
SDL_VideoDisplay *SDL_GetVideoDisplay(SDL_DisplayID id);
SDL_VideoDisplay *SDL_GetVideoDisplayForWindow(SDL_Window *window);
SDL_DisplayData *SDL_GetDisplayDriverDataForWindow(SDL_Window *window);
SDL_Cursor *SDL_CreateCursor(const Uint8 *data, const Uint8 *mask, int w, int h, int hot_x, int hot_y);
void SDL_SetDefaultCursor(SDL_Cursor *cursor);
void SDL_SendMouseMotion(Uint64 ts, SDL_Window *window, SDL_MouseID mouseID, bool relative, float x, float y);
#endif
EOF

cat > "$work/sdl3/src/video/SDL_sysvideo.h" <<'EOF'
#ifndef MOCK_SDL3_SYSVIDEO_H
#define MOCK_SDL3_SYSVIDEO_H
#endif
EOF

cat > "$work/sdl3/src/events/SDL_mouse_c.h" <<'EOF'
#ifndef MOCK_SDL3_MOUSE_C_H
#define MOCK_SDL3_MOUSE_C_H
typedef struct SDL_Mouse {
    SDL_Cursor *(*CreateCursor)(SDL_Surface *surface, int hot_x, int hot_y);
    bool (*ShowCursor)(SDL_Cursor *cursor);
    bool (*MoveCursor)(SDL_Cursor *cursor);
    void (*FreeCursor)(SDL_Cursor *cursor);
    bool (*WarpMouse)(SDL_Window *window, float x, float y);
    bool (*WarpMouseGlobal)(float x, float y);
    SDL_Window *focus;
    float x, y;
    SDL_Cursor *def_cursor;
    SDL_Cursor *cur_cursor;
    bool cursor_visible;
    bool pointer_active;
    bool relative_mode;
} SDL_Mouse;
SDL_Mouse *SDL_GetMouse(void);
#endif
EOF

cat > "$work/sdl3/src/video/kmsdrm/SDL_kmsdrmdyn.h" <<'EOF'
#ifndef MOCK_SDL3_KMSDRMDYN_H
#define MOCK_SDL3_KMSDRMDYN_H
int KMSDRM_gbm_device_is_format_supported(struct gbm_device *gbm, uint32_t fmt, uint32_t usage);
int KMSDRM_drmGetCap(int fd, uint64_t cap, uint64_t *val);
struct gbm_bo *KMSDRM_gbm_bo_create(struct gbm_device *gbm, uint32_t w, uint32_t h, uint32_t fmt, uint32_t flags);
void KMSDRM_gbm_bo_destroy(struct gbm_bo *bo);
uint32_t KMSDRM_gbm_bo_get_stride(struct gbm_bo *bo);
int KMSDRM_gbm_bo_write(struct gbm_bo *bo, const void *buf, size_t count);
union gbm_bo_handle KMSDRM_gbm_bo_get_handle(struct gbm_bo *bo);
drmModeAtomicReq *KMSDRM_drmModeAtomicAlloc(void);
int KMSDRM_drmModeSetCursor(int fd, uint32_t crtcId, uint32_t bo_handle, uint32_t w, uint32_t h);
int KMSDRM_drmModeSetCursor2(int fd, uint32_t crtcId, uint32_t bo_handle, uint32_t w, uint32_t h, int32_t hot_x, int32_t hot_y);
int KMSDRM_drmModeMoveCursor(int fd, uint32_t crtcId, int x, int y);
#endif
EOF

cat > "$work/sdl3_test.c" <<'EOF'
#include "src/video/kmsdrm/SDL_kmsdrmmouse.c"

enum OpKind { OP_SET = 1, OP_SET2 = 2, OP_MOVE = 3, OP_DESTROY_BO = 4 };
struct Op {
    enum OpKind kind;
    uint32_t handle;
    int x, y;
    int hot_x, hot_y;
};

static struct Op g_ops[128];
static int g_op_count = 0;
static uint32_t g_next_handle = 200;
static struct gbm_device g_gbm_dev;
static drmModeCrtc g_crtc = { .crtc_id = 77 };
static SDL_VideoData g_viddata;
static SDL_VideoDevice g_vdev;
static SDL_DisplayData g_dispdata;
static SDL_VideoDisplay g_display;
static SDL_Window g_window = { .id = 1 };
static SDL_Mouse g_mouse;

static void reset_ops(void) { g_op_count = 0; }
static void push_op(enum OpKind kind, uint32_t handle, int x, int y, int hx, int hy) {
    if (g_op_count >= 128) abort();
    g_ops[g_op_count++] = (struct Op){ kind, handle, x, y, hx, hy };
}

#define CHECK(cond) do { \
    if (!(cond)) { \
        fprintf(stderr, "SDL3 FAIL at line %d: %s\n", __LINE__, #cond); \
        exit(1); \
    } \
} while (0)

SDL_VideoDevice *SDL_GetVideoDevice(void) { return &g_vdev; }
SDL_DisplayID *SDL_GetDisplays(int *count) {
    if (count) *count = 1;
    SDL_DisplayID *ids = calloc(2, sizeof(SDL_DisplayID));
    ids[0] = 1;
    ids[1] = 0;
    return ids;
}
SDL_VideoDisplay *SDL_GetVideoDisplay(SDL_DisplayID id) { return id == 1 ? &g_display : NULL; }
SDL_VideoDisplay *SDL_GetVideoDisplayForWindow(SDL_Window *window) { return window ? &g_display : NULL; }
SDL_DisplayData *SDL_GetDisplayDriverDataForWindow(SDL_Window *window) { return window ? &g_dispdata : NULL; }
SDL_Mouse *SDL_GetMouse(void) { return &g_mouse; }

/* Unused atomic helpers referenced under USE_ATOMIC_CURSOR == 0. */
void drm_atomic_set_plane_props(SDL_DisplayData *d, struct KMSDRM_PlaneInfo *i) { (void)d; (void)i; }
int drm_atomic_commit(SDL_VideoDevice *v, SDL_DisplayData *d, bool b, bool m) { (void)v; (void)d; (void)b; (void)m; return 0; }
int add_plane_property(drmModeAtomicReq *r, struct KMSDRM_plane *p, const char *n, uint64_t val) { (void)r; (void)p; (void)n; (void)val; return 0; }
bool setup_plane(SDL_VideoDevice *v, SDL_DisplayData *d, struct KMSDRM_plane **p, uint32_t t) { (void)v; (void)d; (void)p; (void)t; return true; }
void free_plane(struct KMSDRM_plane **p) { (void)p; }
KMSDRM_FBInfo *KMSDRM_FBFromBO(SDL_VideoDevice *v, struct gbm_bo *b) { (void)v; (void)b; return NULL; }
drmModeAtomicReq *KMSDRM_drmModeAtomicAlloc(void) { return NULL; }

static SDL_Cursor *make_cursor(int hot_x, int hot_y) {
    static Uint32 pixels[64];
    SDL_Surface s = { .w = 8, .h = 8, .pitch = 32, .format = SDL_PIXELFORMAT_ARGB8888, .pixels = pixels };
    return g_mouse.CreateCursor(&s, hot_x, hot_y);
}

SDL_Cursor *SDL_CreateCursor(const Uint8 *data, const Uint8 *mask, int w, int h, int hot_x, int hot_y) {
    (void)data; (void)mask; (void)w; (void)h;
    return make_cursor(hot_x, hot_y);
}

void SDL_SetDefaultCursor(SDL_Cursor *cursor) {
    g_mouse.def_cursor = cursor;
    g_mouse.cur_cursor = cursor;
}

void SDL_SendMouseMotion(Uint64 ts, SDL_Window *window, SDL_MouseID mouseID, bool relative, float x, float y) {
    (void)ts; (void)window; (void)mouseID; (void)relative;
    g_mouse.x = x;
    g_mouse.y = y;
    if (g_mouse.cursor_visible && !g_mouse.relative_mode && g_mouse.MoveCursor && g_mouse.cur_cursor) {
        g_mouse.MoveCursor(g_mouse.cur_cursor);
    }
}

int KMSDRM_gbm_device_is_format_supported(struct gbm_device *gbm, uint32_t fmt, uint32_t usage) {
    (void)gbm; (void)fmt; (void)usage; return 1;
}
int KMSDRM_drmGetCap(int fd, uint64_t cap, uint64_t *val) {
    (void)fd; (void)cap; *val = 64; return 0;
}
struct gbm_bo *KMSDRM_gbm_bo_create(struct gbm_device *gbm, uint32_t w, uint32_t h, uint32_t fmt, uint32_t flags) {
    (void)gbm; (void)fmt; (void)flags;
    struct gbm_bo *bo = calloc(1, sizeof(*bo));
    bo->handle = g_next_handle++;
    bo->w = w; bo->h = h; bo->stride = w * 4;
    return bo;
}
void KMSDRM_gbm_bo_destroy(struct gbm_bo *bo) {
    push_op(OP_DESTROY_BO, bo->handle, 0, 0, 0, 0);
    free(bo);
}
uint32_t KMSDRM_gbm_bo_get_stride(struct gbm_bo *bo) { return bo->stride; }
int KMSDRM_gbm_bo_write(struct gbm_bo *bo, const void *buf, size_t count) { (void)bo; (void)buf; (void)count; return 0; }
union gbm_bo_handle KMSDRM_gbm_bo_get_handle(struct gbm_bo *bo) { union gbm_bo_handle h; h.u32 = bo->handle; return h; }
int KMSDRM_drmModeSetCursor(int fd, uint32_t crtcId, uint32_t bo_handle, uint32_t w, uint32_t h) {
    (void)fd; CHECK(crtcId == 77); (void)w; (void)h;
    push_op(OP_SET, bo_handle, 0, 0, 0, 0);
    return 0;
}
int KMSDRM_drmModeSetCursor2(int fd, uint32_t crtcId, uint32_t bo_handle, uint32_t w, uint32_t h, int32_t hot_x, int32_t hot_y) {
    (void)fd; CHECK(crtcId == 77); (void)w; (void)h;
    push_op(OP_SET2, bo_handle, 0, 0, hot_x, hot_y);
    return 0;
}
int KMSDRM_drmModeMoveCursor(int fd, uint32_t crtcId, int x, int y) {
    (void)fd; CHECK(crtcId == 77);
    push_op(OP_MOVE, 0, x, y, 0, 0);
    return 0;
}

int main(void) {
    g_viddata.drm_fd = 9;
    g_viddata.gbm_dev = &g_gbm_dev;
    g_vdev.internal = &g_viddata;
    g_dispdata.crtc.crtc = &g_crtc;
    g_display.internal = &g_dispdata;
    g_mouse.cursor_visible = true;

    /* 1. Startup -> zero DRM cursor ioctls. */
    CHECK(KMSDRM_CreateCursorBO(&g_display));
    KMSDRM_InitMouse(&g_vdev, &g_display);
    g_mouse.focus = &g_window;
    CHECK(g_mouse.ShowCursor(g_mouse.cur_cursor));
    CHECK(g_op_count == 0);
    CHECK(!g_dispdata.cursor_activated && !g_dispdata.cursor_shown);

    /* 2. Custom cursor before pointer motion -> zero ioctls. */
    SDL_Cursor *custom = make_cursor(2, 4);
    g_mouse.cur_cursor = custom;
    CHECK(g_mouse.ShowCursor(custom));
    CHECK(g_op_count == 0);

    /* 3. Programmatic WarpMouse before pointer motion -> zero ioctls, no activation. */
    CHECK(g_mouse.WarpMouseGlobal(320.0f, 240.0f));
    CHECK((int)g_mouse.x == 320 && (int)g_mouse.y == 240);
    CHECK(!g_dispdata.cursor_activated && !g_dispdata.cursor_shown && !g_dispdata.warping_cursor);
    CHECK(g_op_count == 0);

    /* 4. First real pointer move -> MoveCursor(120,80) strictly BEFORE SetCursor2(2,4). */
    g_mouse.x = 120.0f; g_mouse.y = 80.0f;
    CHECK(g_mouse.MoveCursor(custom));
    CHECK(g_dispdata.cursor_activated && g_dispdata.cursor_shown);
    CHECK(g_op_count == 3);
    CHECK(g_ops[0].kind == OP_MOVE && g_ops[0].x == 120 && g_ops[0].y == 80);
    CHECK(g_ops[1].kind == OP_SET2 && g_ops[1].handle != 0 && g_ops[1].hot_x == 2 && g_ops[1].hot_y == 4);
    CHECK(g_ops[2].kind == OP_MOVE && g_ops[2].x == 120 && g_ops[2].y == 80);

    /* 5. Subsequent pointer move -> only MoveCursor. */
    reset_ops();
    g_mouse.x = 140.0f; g_mouse.y = 90.0f;
    CHECK(g_mouse.MoveCursor(custom));
    CHECK(g_op_count == 1 && g_ops[0].kind == OP_MOVE && g_ops[0].x == 140 && g_ops[0].y == 90);

    /* 6. Cursor switch while visible -> immediately dumps new cursor. */
    reset_ops();
    g_mouse.cur_cursor = g_mouse.def_cursor;
    CHECK(g_mouse.ShowCursor(g_mouse.def_cursor));
    CHECK(g_op_count == 2 && g_ops[0].kind == OP_MOVE && g_ops[1].kind == OP_SET && g_ops[1].handle != 0);

    /* 7. Hide cursor + idempotent second hide. */
    reset_ops();
    g_mouse.cursor_visible = false;
    CHECK(g_mouse.ShowCursor(NULL));
    CHECK(g_op_count == 1 && g_ops[0].kind == OP_SET && g_ops[0].handle == 0);
    CHECK(!g_dispdata.cursor_shown && g_dispdata.cursor_activated);
    reset_ops();
    CHECK(g_mouse.ShowCursor(NULL));
    CHECK(g_op_count == 0);

    /* 8. Warp while hidden -> zero ioctls. */
    reset_ops();
    CHECK(g_mouse.WarpMouseGlobal(300.0f, 200.0f));
    CHECK((int)g_mouse.x == 300 && (int)g_mouse.y == 200 && g_op_count == 0);

    /* 9. Re-show after hide + warp -> positions at (300,200) before SetCursor2. */
    reset_ops();
    g_mouse.cursor_visible = true;
    g_mouse.cur_cursor = custom;
    CHECK(g_mouse.ShowCursor(custom));
    CHECK(g_op_count == 2);
    CHECK(g_ops[0].kind == OP_MOVE && g_ops[0].x == 300 && g_ops[0].y == 200);
    CHECK(g_ops[1].kind == OP_SET2 && g_ops[1].handle != 0);
    CHECK(g_dispdata.cursor_shown);

    /* 10. Warp while visible -> exactly one MoveCursor. */
    reset_ops();
    CHECK(g_mouse.WarpMouseGlobal(50.0f, 60.0f));
    CHECK(g_op_count == 1 && g_ops[0].kind == OP_MOVE && g_ops[0].x == 50 && g_ops[0].y == 60);

    /* 11. DestroyCursorBO while visible -> SetCursor(0) strictly BEFORE gbm_bo_destroy; recreate re-shows. */
    reset_ops();
    KMSDRM_DestroyCursorBO(&g_vdev, &g_display);
    CHECK(g_op_count == 2 && g_ops[0].kind == OP_SET && g_ops[0].handle == 0 && g_ops[1].kind == OP_DESTROY_BO);
    CHECK(!g_dispdata.cursor_shown && g_dispdata.cursor_bo == NULL);

    reset_ops();
    CHECK(KMSDRM_CreateCursorBO(&g_display));
    CHECK(g_mouse.ShowCursor(custom));
    CHECK(g_op_count == 2 && g_ops[0].kind == OP_MOVE && g_ops[1].kind == OP_SET2 && g_dispdata.cursor_shown);

    /* 12. DestroyCursorBO on unactivated display -> zero SetCursor calls. */
    KMSDRM_DestroyCursorBO(&g_vdev, &g_display);
    g_dispdata.cursor_activated = false;
    g_mouse.pointer_active = false;
    reset_ops();
    CHECK(KMSDRM_CreateCursorBO(&g_display));
    CHECK(g_mouse.ShowCursor(custom));
    KMSDRM_DestroyCursorBO(&g_vdev, &g_display);
    CHECK(g_op_count == 1 && g_ops[0].kind == OP_DESTROY_BO);

    /* 13. Captured/hidden gameplay-to-menu WITH physical mouse motion -> cursor appears on ShowCursor. */
    CHECK(KMSDRM_CreateCursorBO(&g_display));
    g_dispdata.cursor_activated = false;
    g_mouse.pointer_active = false;
    g_mouse.relative_mode = true;
    g_mouse.cursor_visible = false;
    reset_ops();
    CHECK(g_mouse.ShowCursor(NULL));
    CHECK(g_op_count == 0);
    /* Physical evdev mouse moved during captured gameplay without MoveCursor ever firing. */
    g_mouse.pointer_active = true;
    /* Game exits relative mode, warps to menu center, and enables menu cursor. */
    g_mouse.relative_mode = false;
    CHECK(g_mouse.WarpMouseGlobal(320.0f, 240.0f));
    CHECK(g_op_count == 0);
    g_mouse.cursor_visible = true;
    CHECK(g_mouse.ShowCursor(custom));
    CHECK(g_dispdata.cursor_activated && g_dispdata.cursor_shown);
    CHECK(g_op_count == 2);
    CHECK(g_ops[0].kind == OP_MOVE && g_ops[0].x == 320 && g_ops[0].y == 240);
    CHECK(g_ops[1].kind == OP_SET2 && g_ops[1].handle != 0);

    /* 14. Captured/hidden gameplay-to-menu WITHOUT physical mouse motion -> still no cursor. */
    KMSDRM_DestroyCursorBO(&g_vdev, &g_display);
    CHECK(KMSDRM_CreateCursorBO(&g_display));
    g_dispdata.cursor_activated = false;
    g_mouse.pointer_active = false;
    g_mouse.relative_mode = false;
    g_mouse.cursor_visible = true;
    reset_ops();
    CHECK(g_mouse.WarpMouseGlobal(320.0f, 240.0f));
    CHECK(g_mouse.ShowCursor(custom));
    CHECK(!g_dispdata.cursor_activated && !g_dispdata.cursor_shown);
    CHECK(g_op_count == 0);
    KMSDRM_DestroyCursorBO(&g_vdev, &g_display);

    g_mouse.FreeCursor(custom);
    g_mouse.FreeCursor(g_mouse.def_cursor);
    return 0;
}
EOF

cc -std=c11 -Wall -Wextra -Werror -Wno-unused-function -Wno-unused-parameter -Wno-sign-compare -I"$work/sys_inc" -I"$work/sdl3/src" -I"$work/sdl3" \
    "$work/sdl3_test.c" -lm -o "$work/sdl3_test"
"$work/sdl3_test"
echo "PASS: SDL3 patched SDL_kmsdrmmouse.c state-machine & ioctl-order tests (14/14)"
