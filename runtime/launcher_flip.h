/* Private Launcher state. All calls run on raylib's single DRM event owner.
 * At most one page flip can be outstanding. Never pass a BO address through
 * user_data: a late duplicate event must not dereference a recycled pointer. */
#ifndef GIZLET_LAUNCHER_FLIP_H
#define GIZLET_LAUNCHER_FLIP_H
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

typedef struct {
    uint64_t trial, display, frame, cookie;
    uint32_t crtc, framebuffer, sequence, sec, usec;
} LauncherFlip;

typedef struct {
    uintptr_t serial;
    uint64_t display;
    bool visible;
    int fd;
    LauncherFlip pending, completed;
    void *old;
} LauncherDisplay;

/* Changing display ownership invalidates evidence, not BO ownership. Keep
 * the old buffer pinned until its event or a successful replacement modeset. */
static inline void LauncherDisplayChange(LauncherDisplay *d, bool visible) {
    d->visible = visible;
    d->completed = (LauncherFlip){0};
    if (d->display != UINT64_MAX) ++d->display;
    else d->visible = false;
}

static inline uintptr_t LauncherReserve(LauncherDisplay *d, int fd, uint32_t crtc,
        uint32_t fb, void *old, uint64_t trial, uint64_t frame) {
    if (!d->visible || d->pending.cookie || d->serial == UINTPTR_MAX ||
        fd < 0 || !crtc || !fb || !old) return 0;
    d->old = old;
    d->fd = fd;
    d->pending = (LauncherFlip){
        .trial = trial, .frame = frame, .display = d->display,
        .cookie = ++d->serial, .crtc = crtc, .framebuffer = fb,
    };
    return d->serial;
}

/* Submission failed. The old BO is still current and must stay locked. */
static inline void LauncherReject(LauncherDisplay *d, uintptr_t cookie) {
    if (cookie && cookie == d->pending.cookie) {
        d->pending = (LauncherFlip){0};
        d->old = NULL;
    }
}

/* Called only on a matching flip event or once a modeset has replaced both
 * scanout buffers. Consume the release reference exactly once. */
static inline void *LauncherRetire(LauncherDisplay *d) {
    void *old = d->old;
    d->old = NULL;
    d->pending = (LauncherFlip){0};
    return old;
}

static inline void *LauncherComplete(LauncherDisplay *d, int fd, uintptr_t cookie,
        uint32_t crtc, uint32_t current_fb, uint32_t sequence, uint32_t sec, uint32_t usec) {
    LauncherFlip request = d->pending;
    if (!cookie || cookie != request.cookie || fd != d->fd || crtc != request.crtc)
        return NULL;
    /* sequence is an opaque 32-bit KMS sample. Zero is valid after wrap. */
    if (d->visible && d->display == request.display && current_fb == request.framebuffer &&
        request.trial && request.frame && usec < 1000000) {
        d->completed = request;
        d->completed.sequence = sequence;
        d->completed.sec = sec;
        d->completed.usec = usec;
    }
    return LauncherRetire(d);
}

static inline int LauncherRead(LauncherDisplay *d, LauncherFlip *out) {
    if (!d->visible) return 0;
    if (d->completed.cookie && d->completed.display == d->display) {
        *out = d->completed;
        d->completed = (LauncherFlip){0};
        return 2;
    }
    if (d->pending.trial && d->pending.display == d->display) {
        *out = d->pending;
        return 1;
    }
    return 0;
}

#endif
