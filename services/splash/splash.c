/* gizlet-splash: the boot splash on the LCD, from early boot until the
 * Launcher takes the display.
 *
 * Started by gizlet-splash.service beside the early mounts, it draws on
 * /dev/fb0 with the console's tty in KD_GRAPHICS, so fbcon draws nothing over
 * it. The bar follows the boot through files in /run: /run/gizlet-var (the
 * writable /var), /run/gizlet-data.ready (the data partition) and
 * /run/gizlet-launcher-release (the Launcher selected).
 *
 * /run/gizlet-splash.sock (0600) takes one line per command:
 *   finish         Beat 3: a 280 ms ending into black. The connection closes
 *                  once the screen is black and the console is back in text mode.
 *   stop           Clear the screen and exit at once, for a custom boot.ini
 *                  entry or the recovery shell.
 *   keepalive      Disable the 45 s auto-exit watchdog during long early-boot
 *                  tasks such as offline storage migration.
 *   status <msg>   Enable keepalive and show a short ASCII progress line below
 *                  the bar without black-screening.
 * A Launcher connects as it starts and sends finish right before it opens the
 * display; a connection that closes without a command counts as finish.
 * A Launcher too old to connect is noticed by /run/gizlet-launcher.pid: with
 * no connection 300 ms after it appears, the splash finishes by itself. After
 * 45 s it finishes in any case, unless keepalive is active.
 *
 * The socket exists before anything else happens, and only then is systemd
 * told the splash is ready (Type=notify): the units after it, the session
 * among them, always find it, and a stop sent while the splash still waits
 * for the framebuffer ends it before it draws anything.
 *
 * `gizlet-splash stop` and `gizlet-splash finish` send a command and wait for
 * the splash to end, up to a second; `gizlet-splash keepalive` and
 * `gizlet-splash status <msg>` send and return at once. Without a running
 * splash they do nothing. Without a framebuffer (QEMU) the splash exits at
 * once with status 0. */
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/fb.h>
#include <linux/input.h>
#include <linux/kd.h>
#include <poll.h>
#include <signal.h>
#include <stdarg.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/reboot.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#include "../power/battery.h"
#include "../power/critical.h"
#include "boot_guard.h"
#include "boot_guard_render.h"
#include "render.h"
#include "timeline.h"

#define SOCKET_PATH "/run/gizlet-splash.sock"
#define FB_LOCK_PATH "/run/gizlet-splash.lock"
#define BOOT_GUARD_STAMP "/run/gizlet-boot-guard.done"
#define SPLASH_STAMP "/run/gizlet-splash.done"
#define FB_PATH "/dev/fb0"
#define LAUNCHER_PID "/run/gizlet-launcher.pid"
#define FRAME_SECONDS (1.0 / 60)
#define MAX_CLIENTS 4

static const char *const milestone_paths[TL_MILESTONES] = {
    "/run/gizlet-var",
    "/run/gizlet-data.ready",
    "/run/gizlet-launcher-release",
};

static volatile sig_atomic_t signalled;

static void on_signal(int sig) {
    (void)sig;
    signalled = 1;
}

static double now(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return ts.tv_sec + ts.tv_nsec / 1e9;
}

static void say(const char *format, ...) __attribute__((format(printf, 1, 2)));
static void say(const char *format, ...) {
    va_list args;
    va_start(args, format);
    fputs("gizlet-splash: ", stderr);
    vfprintf(stderr, format, args);
    fputc('\n', stderr);
    va_end(args);
}

static const char *env_or_default(const char *name, const char *fallback) {
    const char *val = getenv(name);
    return (val && val[0]) ? val : fallback;
}

static void touch_stamp(const char *path) {
    if (!path || !path[0])
        return;
    int fd = open(path, O_WRONLY | O_CREAT | O_CLOEXEC, 0644);
    if (fd >= 0)
        close(fd);
}

/* Non-blocking exclusive advisory lock serializing /dev/fb0 ownership between
 * `gizlet-splash --boot-guard` and `gizlet-splash`.
 * Returns: >= 0 lock fd held until close(); -1 if the lock file could not be
 * opened (fail-open); -2 if another splash/boot-guard instance already owns it. */
static int acquire_fb_lock(void) {
    const char *path = env_or_default("GIZLET_SPLASH_LOCK", FB_LOCK_PATH);
    int fd = open(path, O_RDWR | O_CREAT | O_CLOEXEC, 0600);
    if (fd < 0)
        return -1;
    if (flock(fd, LOCK_EX | LOCK_NB) < 0) {
        int err = errno;
        close(fd);
        return (err == EWOULDBLOCK || err == EAGAIN) ? -2 : -1;
    }
    return fd;
}

/* ---- The client side: `gizlet-splash stop|finish|keepalive|status ...` ---- */

static int send_command(const char *command, bool wait_close) {
    int fd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
    if (fd < 0)
        return 1;
    struct sockaddr_un addr = {.sun_family = AF_UNIX};
    strncpy(addr.sun_path, SOCKET_PATH, sizeof(addr.sun_path) - 1);
    if (connect(fd, (struct sockaddr *)&addr, sizeof(addr)) < 0) {
        /* No splash: nothing to stop or update. */
        close(fd);
        return 0;
    }
    char line[TL_COMMAND_MAX + 1];
    int n = snprintf(line, sizeof(line), "%s\n", command);
    if (n < 0) {
        close(fd);
        return 1;
    }
    size_t len = (size_t)n < sizeof(line) ? (size_t)n : sizeof(line) - 1;
    line[len - 1] = '\n';
    /* MSG_NOSIGNAL: a splash that exits after connect() is no error, and
     * boot-session runs with SIGPIPE at its default. */
    if (send(fd, line, len, MSG_NOSIGNAL) != (ssize_t)len || !wait_close) {
        close(fd);
        return 0;
    }
    double deadline = now() + 1.0;
    for (;;) {
        int left = (int)((deadline - now()) * 1000);
        if (left <= 0)
            break;
        struct pollfd p = {.fd = fd, .events = POLLIN};
        int ready = poll(&p, 1, left);
        if (ready < 0 && errno == EINTR)
            continue;
        if (ready <= 0)
            break;
        char buffer[64];
        ssize_t got = read(fd, buffer, sizeof(buffer));
        if (got < 0 && errno == EINTR)
            continue;
        if (got <= 0)
            break;
    }
    close(fd);
    return 0;
}

/* ---- The panel's mode, for the init line ---- */

/* Layouts of <drm/drm_mode.h> (MIT), which the build's headers may lack. */
struct splash_drm_modeinfo {
    uint32_t clock;
    uint16_t hdisplay, hsync_start, hsync_end, htotal, hskew;
    uint16_t vdisplay, vsync_start, vsync_end, vtotal, vscan;
    uint32_t vrefresh, flags, type;
    char name[32];
};
struct splash_drm_card_res {
    uint64_t fb_id_ptr, crtc_id_ptr, connector_id_ptr, encoder_id_ptr;
    uint32_t count_fbs, count_crtcs, count_connectors, count_encoders;
    uint32_t min_width, max_width, min_height, max_height;
};
struct splash_drm_crtc {
    uint64_t set_connectors_ptr;
    uint32_t count_connectors, crtc_id, fb_id, x, y, gamma_size, mode_valid;
    struct splash_drm_modeinfo mode;
};
#define SPLASH_DRM_DROP_MASTER _IO('d', 0x1f)
#define SPLASH_DRM_GETRESOURCES _IOWR('d', 0xA0, struct splash_drm_card_res)
#define SPLASH_DRM_GETCRTC _IOWR('d', 0xA1, struct splash_drm_crtc)

static int drm_ioctl_retry(int fd, unsigned long req, void *arg) {
    int rc;
    do {
        rc = ioctl(fd, req, arg);
    } while (rc < 0 && errno == EINTR);
    return rc;
}

/* Parses "card<N>" (non-empty ASCII digits only) into *index_out. */
static bool parse_drm_card_index(const char *name, uint32_t *index_out) {
    if (strncmp(name, "card", 4) != 0 || name[4] == '\0')
        return false;
    uint32_t val = 0;
    for (const char *p = name + 4; *p != '\0'; p++) {
        if (*p < '0' || *p > '9')
            return false;
        uint32_t digit = (uint32_t)(*p - '0');
        if (val > (UINT32_MAX - digit) / 10u)
            return false;
        val = val * 10u + digit;
    }
    if (index_out)
        *index_out = val;
    return true;
}

/* Discovers up to max_cards "card<N>" entries in dir_path, sorted numerically. */
static size_t discover_drm_cards(const char *dir_path, uint32_t *indices, size_t max_cards) {
    if (max_cards == 0)
        return 0;
    DIR *dir = opendir(dir_path);
    if (!dir)
        return 0;
    size_t count = 0;
    struct dirent *e;
    while ((e = readdir(dir)) != NULL) {
        uint32_t idx = 0;
        if (!parse_drm_card_index(e->d_name, &idx))
            continue;
        if (count == max_cards && idx >= indices[count - 1])
            continue;
        size_t pos = count < max_cards ? count++ : max_cards - 1;
        while (pos > 0 && indices[pos - 1] > idx) {
            indices[pos] = indices[pos - 1];
            pos--;
        }
        indices[pos] = idx;
    }
    closedir(dir);
    return count;
}

static bool has_drm_card(const char *dir_path) {
    uint32_t idx[1];
    return discover_drm_cards(dir_path, idx, 1) > 0;
}

static unsigned crtc_refresh_rate(const struct splash_drm_modeinfo *m) {
    if (m->vrefresh)
        return m->vrefresh;
    if (!m->htotal || !m->vtotal)
        return 0;
    return (unsigned)((m->clock * 1000.0) / (m->htotal * (double)m->vtotal) + 0.5);
}

/* The refresh rate of the active CRTC, or 0. Asked once, before the first
 * frame, while the screen is still black. */
static unsigned refresh_rate(void) {
    uint32_t cards[16];
    size_t ncards = discover_drm_cards("/dev/dri", cards, 16);
    unsigned fallback = 0;
    for (size_t c = 0; c < ncards; c++) {
        char path[32];
        snprintf(path, sizeof(path), "/dev/dri/card%u", (unsigned)cards[c]);
        int fd = open(path, O_RDWR | O_CLOEXEC);
        if (fd < 0)
            continue;
        /* Drop master immediately so early boot never blocks DRM handoff. */
        (void)drm_ioctl_retry(fd, SPLASH_DRM_DROP_MASTER, NULL);
        uint32_t crtcs[16];
        struct splash_drm_card_res res = {0};
        if (drm_ioctl_retry(fd, SPLASH_DRM_GETRESOURCES, &res) == 0 && res.count_crtcs > 0) {
            uint32_t count = res.count_crtcs < 16 ? res.count_crtcs : 16;
            memset(&res, 0, sizeof(res));
            res.count_crtcs = count;
            res.crtc_id_ptr = (uint64_t)(uintptr_t)crtcs;
            if (drm_ioctl_retry(fd, SPLASH_DRM_GETRESOURCES, &res) == 0) {
                uint32_t n = res.count_crtcs < count ? res.count_crtcs : count;
                for (uint32_t i = 0; i < n; i++) {
                    struct splash_drm_crtc crtc = {.crtc_id = crtcs[i]};
                    if (drm_ioctl_retry(fd, SPLASH_DRM_GETCRTC, &crtc) == 0 && crtc.mode_valid) {
                        unsigned r = crtc_refresh_rate(&crtc.mode);
                        if (r) {
                            if (crtc.fb_id != 0) {
                                close(fd);
                                return r;
                            }
                            if (!fallback)
                                fallback = r;
                        }
                    }
                }
            }
        }
        close(fd);
    }
    return fallback;
}

/* ---- The framebuffer ---- */

struct framebuffer {
    int fd;
    uint8_t *map;
    size_t map_len;
    /* The visible area. */
    uint8_t *base;
    int w, h;
    long stride;
    struct pixfmt format;
    bool vsync;
};

/* Waits up to a second for /dev/fb0 while a DRM device exists; false without one. */
static bool wait_for_framebuffer(void) {
    for (int i = 0; i < 50; i++) {
        if (access(FB_PATH, F_OK) == 0)
            return true;
        if (!has_drm_card("/sys/class/drm"))
            return false;
        usleep(20000);
    }
    return false;
}

static bool open_framebuffer(struct framebuffer *fb) {
    memset(fb, 0, sizeof(*fb));
    fb->fd = open(FB_PATH, O_RDWR | O_CLOEXEC);
    if (fb->fd < 0) {
        say("%s: %s", FB_PATH, strerror(errno));
        return false;
    }
    struct fb_var_screeninfo var;
    struct fb_fix_screeninfo fix;
    if (ioctl(fb->fd, FBIOGET_VSCREENINFO, &var) < 0 || ioctl(fb->fd, FBIOGET_FSCREENINFO, &fix) < 0) {
        say("cannot read the framebuffer's mode: %s", strerror(errno));
        close(fb->fd);
        return false;
    }
    fb->format = (struct pixfmt){(int)(var.bits_per_pixel + 7) / 8, (int)var.red.offset,   (int)var.red.length,
                                 (int)var.green.offset,             (int)var.green.length, (int)var.blue.offset,
                                 (int)var.blue.length};
    fb->w = (int)var.xres, fb->h = (int)var.yres, fb->stride = fix.line_length;
    size_t visible_end = (size_t)(var.yoffset + var.yres) * fix.line_length;
    if (fix.type != FB_TYPE_PACKED_PIXELS || fix.visual != FB_VISUAL_TRUECOLOR || var.bits_per_pixel % 8 ||
        !pixfmt_valid(&fb->format) || fb->w < 160 || fb->h < 120 || fb->w > 8192 || fb->h > 8192 ||
        fb->stride < (long)fb->w * fb->format.bytes || visible_end > fix.smem_len ||
        (size_t)(var.xoffset + var.xres) * fb->format.bytes > fix.line_length) {
        say("unsupported framebuffer: %ux%u, %u bpp, visual %u", var.xres, var.yres, var.bits_per_pixel, fix.visual);
        close(fb->fd);
        return false;
    }
    fb->map_len = fix.smem_len;
    fb->map = mmap(NULL, fb->map_len, PROT_READ | PROT_WRITE, MAP_SHARED, fb->fd, 0);
    if (fb->map == MAP_FAILED) {
        say("cannot map the framebuffer: %s", strerror(errno));
        close(fb->fd);
        return false;
    }
    fb->base = fb->map + (size_t)var.yoffset * fix.line_length + (size_t)var.xoffset * fb->format.bytes;
    fb->vsync = true;
    return true;
}

static void clear_framebuffer(struct framebuffer *fb) {
    for (int y = 0; y < fb->h; y++)
        memset(fb->base + y * fb->stride, 0, (size_t)fb->w * fb->format.bytes);
}

/* ---- The console ---- */

struct console {
    int fd;
    int mode;
};

/* Puts the console's tty in KD_GRAPHICS so fbcon leaves the framebuffer alone. */
static void take_console(struct console *con) {
    con->fd = open("/dev/tty1", O_RDWR | O_NOCTTY | O_CLOEXEC);
    if (con->fd < 0)
        con->fd = open("/dev/tty0", O_RDWR | O_NOCTTY | O_CLOEXEC);
    if (con->fd < 0)
        return;
    if (ioctl(con->fd, KDGETMODE, &con->mode) < 0)
        con->mode = KD_TEXT;
    if (ioctl(con->fd, KDSETMODE, KD_GRAPHICS) < 0)
        say("cannot set the console to graphics mode: %s", strerror(errno));
}

/* Back to text mode on an empty console with no cursor: what fbcon redraws is black. */
static void release_console(struct console *con) {
    if (con->fd < 0)
        return;
    static const char clear[] = "\033[2J\033[H\033[?25l";
    if (write(con->fd, clear, sizeof(clear) - 1) < 0) {
        /* Nothing to do: the console stays as it was. */
    }
    ioctl(con->fd, KDSETMODE, con->mode);
    close(con->fd);
    con->fd = -1;
}

/* ---- The socket ---- */

struct client {
    int fd;
    struct tl_client state;
};

static int listen_socket(void) {
    int fd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC | SOCK_NONBLOCK, 0);
    if (fd < 0)
        return -1;
    struct sockaddr_un addr = {.sun_family = AF_UNIX};
    strncpy(addr.sun_path, SOCKET_PATH, sizeof(addr.sun_path) - 1);
    unlink(SOCKET_PATH);
    mode_t old = umask(077);
    int bound = bind(fd, (struct sockaddr *)&addr, sizeof(addr));
    umask(old);
    if (bound < 0 || listen(fd, MAX_CLIENTS) < 0) {
        say("%s: %s", SOCKET_PATH, strerror(errno));
        close(fd);
        unlink(SOCKET_PATH);
        return -1;
    }
    return fd;
}

/* Reads what CLIENT sent; returns the strongest command and sets *GONE when it closed. */
static enum tl_command read_client(struct client *c, bool *gone) {
    enum tl_command result = TL_CMD_NONE;
    *gone = false;
    for (;;) {
        char buffer[64];
        ssize_t got = read(c->fd, buffer, sizeof(buffer));
        if (got < 0 && errno == EINTR)
            continue;
        if (got < 0) {
            if (errno != EAGAIN && errno != EWOULDBLOCK)
                *gone = true;
            break;
        }
        if (got == 0) {
            *gone = true;
            break;
        }
        enum tl_command command = tl_client_feed(&c->state, buffer, (size_t)got);
        if (command > result)
            result = command;
    }
    if (*gone && result == TL_CMD_NONE)
        result = tl_client_closed(&c->state);
    return result;
}

/* ---- The splash ---- */

static void copy_out(struct framebuffer *fb, const struct canvas *c, const struct rect *rects, int n) {
    long area = 0;
    for (int i = 0; i < n; i++)
        area += rect_area(rects[i]);
    /* Wait for vertical blank before large changes such as fades, when the
     * framebuffer supports it, so they do not tear. */
    if (fb->vsync && area * 4 >= (long)fb->w * fb->h) {
        uint32_t crtc = 0;
        if (ioctl(fb->fd, FBIO_WAITFORVSYNC, &crtc) < 0)
            fb->vsync = false;
    }
    for (int i = 0; i < n; i++)
        blit(&fb->format, c, rects[i], fb->base, fb->w, fb->h, fb->stride);
}

/* Tells systemd the splash is ready, its socket in place (Type=notify). */
static void notify_ready(void) {
    const char *path = getenv("NOTIFY_SOCKET");
    struct sockaddr_un addr = {.sun_family = AF_UNIX};
    size_t len = path ? strlen(path) : 0;
    if (!len || len >= sizeof(addr.sun_path) || (path[0] != '/' && path[0] != '@'))
        return;
    memcpy(addr.sun_path, path, len);
    /* An abstract socket's name starts with a NUL byte. */
    if (path[0] == '@')
        addr.sun_path[0] = '\0';
    int fd = socket(AF_UNIX, SOCK_DGRAM | SOCK_CLOEXEC, 0);
    if (fd < 0)
        return;
    if (sendto(fd, "READY=1", 7, MSG_NOSIGNAL, (struct sockaddr *)&addr,
               (socklen_t)(offsetof(struct sockaddr_un, sun_path) + len)) < 0)
        say("cannot tell systemd the splash is ready: %s", strerror(errno));
    close(fd);
}

struct server {
    int listener;
    struct client clients[MAX_CLIENTS];
    int nclients;
    /* Whether a Launcher (or anyone) has connected. */
    bool connected;
    /* Pending keepalive / status updates received from clients. */
    bool keepalive;
    bool status_updated;
    char status[TL_STATUS_MAX];
};

/* Waits up to TIMEOUT ms for connections or commands, takes them, and
 * returns the strongest command received. */
static enum tl_command serve(struct server *sv, int timeout) {
    struct pollfd fds[1 + MAX_CLIENTS];
    int nfds = 0;
    if (sv->listener >= 0)
        fds[nfds++] = (struct pollfd){.fd = sv->listener, .events = POLLIN};
    for (int i = 0; i < sv->nclients; i++)
        fds[nfds++] = (struct pollfd){.fd = sv->clients[i].fd, .events = POLLIN};
    if (poll(fds, (nfds_t)nfds, timeout) < 0 && errno != EINTR)
        usleep(1000);
    if (sv->listener >= 0 && (fds[0].revents & POLLIN)) {
        int fd;
        while ((fd = accept4(sv->listener, NULL, NULL, SOCK_NONBLOCK | SOCK_CLOEXEC)) >= 0) {
            if (sv->nclients == MAX_CLIENTS) {
                close(fd);
                continue;
            }
            sv->clients[sv->nclients++] = (struct client){.fd = fd};
            sv->connected = true;
        }
    }
    enum tl_command result = TL_CMD_NONE;
    for (int i = 0; i < sv->nclients;) {
        bool gone;
        enum tl_command command = read_client(&sv->clients[i], &gone);
        if (command > result)
            result = command;
        if (sv->clients[i].state.keepalive) {
            sv->keepalive = true;
            sv->clients[i].state.keepalive = false;
        }
        if (sv->clients[i].state.has_status) {
            memcpy(sv->status, sv->clients[i].state.status, sizeof(sv->status));
            sv->status_updated = true;
            sv->clients[i].state.has_status = false;
        }
        if (gone) {
            close(sv->clients[i].fd);
            sv->clients[i] = sv->clients[--sv->nclients];
        } else {
            i++;
        }
    }
    return result;
}

/* Removes the socket, then closes the connections: whoever waits on one
 * sees the splash gone. */
static void close_server(struct server *sv) {
    if (sv->listener >= 0) {
        close(sv->listener);
        unlink(SOCKET_PATH);
        sv->listener = -1;
    }
    for (int i = 0; i < sv->nclients; i++)
        close(sv->clients[i].fd);
    sv->nclients = 0;
}

static int run(void) {
    /* No SA_RESTART: a signal wakes poll, and the screen is cleared before exit. */
    struct sigaction action = {.sa_handler = on_signal};
    sigemptyset(&action.sa_mask);
    sigaction(SIGTERM, &action, NULL);
    sigaction(SIGINT, &action, NULL);
    sigaction(SIGHUP, &action, NULL);
    signal(SIGPIPE, SIG_IGN);

    const char *splash_stamp = env_or_default("GIZLET_SPLASH_STAMP", SPLASH_STAMP);

    int fb_lock = acquire_fb_lock();
    if (fb_lock == -2) {
        notify_ready();
        say("framebuffer busy (boot guard active); exiting");
        return 0;
    }

    /* The socket first: a stop sent from now on reaches the splash. */
    struct server sv = {.listener = listen_socket()};
    notify_ready();
    if (!wait_for_framebuffer()) {
        say("no framebuffer; nothing to show");
        close_server(&sv);
        touch_stamp(splash_stamp);
        if (fb_lock >= 0)
            close(fb_lock);
        return 0;
    }
    char mode[24];
    unsigned rate = refresh_rate();
    struct framebuffer fb;
    if (!open_framebuffer(&fb)) {
        close_server(&sv);
        touch_stamp(splash_stamp);
        if (fb_lock >= 0)
            close(fb_lock);
        return 0;
    }
    if (rate)
        snprintf(mode, sizeof(mode), "%dx%d@%u", fb.w, fb.h, rate);
    else
        snprintf(mode, sizeof(mode), "%dx%d", fb.w, fb.h);
    struct canvas canvas = {calloc((size_t)fb.w * fb.h, sizeof(uint32_t)), fb.w, fb.h};
    struct canvas backdrop = {calloc((size_t)fb.w * fb.h, sizeof(uint32_t)), fb.w, fb.h};
    if (!canvas.px || !backdrop.px) {
        say("out of memory");
        free(canvas.px);
        free(backdrop.px);
        close_server(&sv);
        munmap(fb.map, fb.map_len);
        close(fb.fd);
        if (fb_lock >= 0)
            close(fb_lock);
        return 0;
    }

    struct console console = {.fd = -1};
    double pid_at = -1;
    struct layout layout;
    layout_init(&layout, fb.w, fb.h);
    backdrop_fill(&layout, &backdrop);
    struct timeline tl;
    tl_init(&tl, mode);
    struct tl_frame prev = {0}, cur = {0};
    bool drawn = false;
    say("%s, %d bpp", mode, fb.format.bytes * 8);

    double start = now(), next = 0;
    unsigned frame = 0;
    const char *ended = "finished";
    for (;;) {
        double t = now() - start;
        /* Commands are read before every frame, the first one included: a
         * stop sent while the splash waited for the framebuffer ends it
         * before it draws. */
        enum tl_command command = serve(&sv, t < next ? (int)((next - t) * 1000) + 1 : 0);
        t = now() - start;
        if (command == TL_CMD_STOP) {
            ended = "stopped";
            break;
        }
        if (sv.keepalive) {
            if (!tl.keepalive)
                say("keepalive at %.2f s", t);
            tl_keepalive(&tl, t);
            sv.keepalive = false;
        }
        if (sv.status_updated) {
            tl_set_status(&tl, sv.status, t);
            say("status: %s", tl.status);
            sv.status_updated = false;
        }
        if (command == TL_CMD_FINISH && tl.handoff_at < 0) {
            tl_finish(&tl, t);
            say("finish at %.2f s", t);
        }
        if (signalled) {
            ended = "ended by a signal";
            break;
        }
        if (t < next)
            continue;
        if (frame % 3 == 0) {
            for (int i = 0; i < TL_MILESTONES; i++) {
                if (tl.milestone_at[i] < 0 && access(milestone_paths[i], F_OK) == 0)
                    tl_milestone(&tl, (enum tl_milestone)i, t);
            }
            if (!sv.connected && pid_at < 0 && access(LAUNCHER_PID, F_OK) == 0)
                pid_at = t;
        }
        const char *why = tl.handoff_at < 0 ? tl_auto_finish_for(&tl, t, sv.connected, pid_at) : NULL;
        if (why) {
            tl_finish(&tl, t);
            say("%s; finishing at %.2f s", why, t);
        }
        if (!drawn)
            take_console(&console);
        tl_advance(&tl, t);
        tl_frame_at(&tl, t, &cur);
        struct rect rects[DAMAGE_RECTS];
        int n = damage_rects(&layout, frame_damage(&layout, drawn ? &prev : NULL, &cur), rects);
        for (int i = 0; i < n; i++)
            paint(&layout, &backdrop, &cur, &canvas, rects[i]);
        copy_out(&fb, &canvas, rects, n);
        prev = cur;
        drawn = true;
        frame++;
        if (cur.done)
            break;
        next = next + FRAME_SECONDS > t ? next + FRAME_SECONDS : t + FRAME_SECONDS;
    }

    /* Black, the console back in text mode, then the connections close: a
     * Launcher waiting for that opens the display on a black screen. A splash
     * stopped before its first frame leaves the screen to whoever has it. */
    if (drawn)
        clear_framebuffer(&fb);
    release_console(&console);
    close_server(&sv);
    munmap(fb.map, fb.map_len);
    close(fb.fd);
    if (!signalled)
        touch_stamp(splash_stamp);
    if (fb_lock >= 0)
        close(fb_lock);
    free(backdrop.px);
    free(canvas.px);
    say("%s after %.2f s", ended, now() - start);
    return 0;
}

/* ---- Early-boot battery guard and offline charging (`--boot-guard`) ---- */

#define BG_MAX_INPUTS 16
#define BG_BITS(n) (((n) + 7) / 8)

static long long now_ms(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (long long)ts.tv_sec * 1000LL + ts.tv_nsec / 1000000LL;
}

static void say_guard(const char *format, ...) __attribute__((format(printf, 1, 2)));
static void say_guard(const char *format, ...) {
    va_list args;
    va_start(args, format);
    fputs("gizlet-boot-guard: ", stderr);
    vfprintf(stderr, format, args);
    fputc('\n', stderr);
    va_end(args);
}

static void bg_write_sysfs_str(const char *path, const char *val) {
    int fd = open(path, O_WRONLY | O_CLOEXEC);
    if (fd < 0) return;
    size_t len = strlen(val);
    ssize_t wrote = write(fd, val, len);
    (void)wrote;
    close(fd);
}

static void bg_set_cpufreq_governor(const char *gov) {
    DIR *dir = opendir("/sys/devices/system/cpu/cpufreq");
    if (!dir) return;
    char line[64];
    int n = snprintf(line, sizeof line, "%s\n", gov);
    if (n <= 0 || (size_t)n >= sizeof line) {
        closedir(dir);
        return;
    }
    struct dirent *e;
    while ((e = readdir(dir)) != NULL) {
        if (strncmp(e->d_name, "policy", 6) != 0) continue;
        char path[320];
        int np = snprintf(path, sizeof path, "/sys/devices/system/cpu/cpufreq/%.64s/scaling_governor", e->d_name);
        if (np > 0 && (size_t)np < sizeof path) bg_write_sysfs_str(path, line);
    }
    closedir(dir);
}

static int bg_find_backlight(char *out, size_t cap) {
    struct dirent **names = NULL;
    int n = scandir("/sys/class/backlight", &names, NULL, alphasort);
    if (n < 0) return 0;
    int found = 0;
    for (int i = 0; i < n; i++) {
        if (!found && names[i]->d_name[0] != '.') {
            int nw = snprintf(out, cap, "/sys/class/backlight/%.200s", names[i]->d_name);
            if (nw > 0 && (size_t)nw < cap) found = 1;
        }
        free(names[i]);
    }
    free(names);
    return found;
}

static void bg_write_int(const char *dir, const char *file, int value) {
    if (!dir || !dir[0]) return;
    char path[320], buf[32];
    int np = snprintf(path, sizeof path, "%s/%s", dir, file);
    if (np <= 0 || (size_t)np >= sizeof path) return;
    int nb = snprintf(buf, sizeof buf, "%d\n", value);
    if (nb <= 0 || (size_t)nb >= sizeof buf) return;
    bg_write_sysfs_str(path, buf);
}

static void bg_read_cmdline(char *buf, size_t cap) {
    if (!cap) return;
    buf[0] = '\0';
    const char *override = getenv("GIZLET_BOOT_CMDLINE");
    if (override) {
        snprintf(buf, cap, "%s", override);
        return;
    }
    int fd = open("/proc/cmdline", O_RDONLY | O_CLOEXEC);
    if (fd < 0) return;
    ssize_t n = read(fd, buf, cap - 1);
    close(fd);
    if (n > 0) buf[n] = '\0';
}

static int bg_test_bit(const unsigned char *bits, int n) { return (bits[n / 8] >> (n % 8)) & 1; }

struct bg_input_dev {
    int fd;
    char name[32];
    bool down;
};

struct bg_inputs {
    struct bg_input_dev devs[BG_MAX_INPUTS];
    int count;
};

static void bg_inputs_close_one(struct bg_inputs *in, int idx) {
    close(in->devs[idx].fd);
    in->devs[idx] = in->devs[--in->count];
}

static void bg_inputs_close_all(struct bg_inputs *in) {
    for (int i = 0; i < in->count; i++) close(in->devs[i].fd);
    in->count = 0;
}

static void bg_inputs_rescan(struct bg_inputs *in, bool *pressed_out) {
    DIR *dir = opendir("/dev/input");
    if (!dir) return;
    struct dirent *e;
    while (in->count < BG_MAX_INPUTS && (e = readdir(dir)) != NULL) {
        if (strncmp(e->d_name, "event", 5) != 0) continue;
        bool open_already = false;
        for (int i = 0; i < in->count; i++) {
            if (strcmp(in->devs[i].name, e->d_name) == 0) {
                open_already = true;
                break;
            }
        }
        if (open_already) continue;
        int fd = openat(dirfd(dir), e->d_name, O_RDONLY | O_NONBLOCK | O_CLOEXEC);
        if (fd < 0) continue;
        unsigned char evbits[BG_BITS(EV_CNT)] = {0};
        unsigned char keybits[BG_BITS(KEY_CNT)] = {0};
        if (ioctl(fd, EVIOCGBIT(0, sizeof evbits), evbits) < 0 || !bg_test_bit(evbits, EV_KEY) ||
            ioctl(fd, EVIOCGBIT(EV_KEY, sizeof keybits), keybits) < 0 || !bg_test_bit(keybits, KEY_POWER)) {
            close(fd);
            continue;
        }
        struct bg_input_dev *d = &in->devs[in->count++];
        memset(d, 0, sizeof *d);
        d->fd = fd;
        snprintf(d->name, sizeof d->name, "%.31s", e->d_name);
        unsigned char state[BG_BITS(KEY_CNT)] = {0};
        if (ioctl(fd, EVIOCGKEY(sizeof state), state) >= 0 && bg_test_bit(state, KEY_POWER)) {
            d->down = true;
            if (pressed_out) *pressed_out = true;
        }
    }
    closedir(dir);
}

static void bg_inputs_drain(struct bg_inputs *in, bool *pressed, bool *released, bool *is_down) {
    for (int i = 0; i < in->count;) {
        struct input_event ev[32];
        ssize_t got;
        bool drop = false;
        while ((got = read(in->devs[i].fd, ev, sizeof ev)) > 0) {
            size_t cnt = (size_t)got / sizeof ev[0];
            for (size_t k = 0; k < cnt; k++) {
                if (ev[k].type == EV_KEY && ev[k].code == KEY_POWER) {
                    if (ev[k].value == 1) {
                        in->devs[i].down = true;
                        *pressed = true;
                    } else if (ev[k].value == 0) {
                        in->devs[i].down = false;
                        *released = true;
                    }
                }
            }
        }
        if (got == 0 || (got < 0 && errno != EAGAIN && errno != EWOULDBLOCK && errno != EINTR)) {
            if (in->devs[i].down) *released = true;
            drop = true;
        }
        if (drop) {
            bg_inputs_close_one(in, i);
        } else {
            i++;
        }
    }
    bool down = false;
    for (int i = 0; i < in->count; i++) down |= in->devs[i].down;
    *is_down = down;
}

/* Clears gizlet-reboot.flag on GIZLETBOOT if we are powering off after a
 * warm reboot (before save-boot-log boot ran), so plugging in a charger next
 * enters offline charging instead of reading a stale reboot flag. */
static void bg_clear_reboot_flag(void) {
    pid_t pid = fork();
    if (pid == 0) {
        execl("/usr/lib/gizlet/save-boot-log", "save-boot-log", "clear-reboot-flag", (char *)NULL);
        _exit(127);
    }
    if (pid < 0) return;
    long long deadline = now_ms() + 5000LL;
    for (;;) {
        int status = 0;
        pid_t w = waitpid(pid, &status, WNOHANG);
        if (w == pid || (w < 0 && errno != EINTR)) break;
        if (now_ms() >= deadline) {
            kill(pid, SIGKILL);
            waitpid(pid, &status, 0);
            break;
        }
        usleep(20000);
    }
}

static int run_boot_guard(bool check_only) {
    const char *stamp = env_or_default("GIZLET_BOOT_GUARD_STAMP", BOOT_GUARD_STAMP);
    if (!check_only && access(stamp, F_OK) == 0) {
        say_guard("already completed this boot; skipping");
        return 0;
    }

    char cmdline[2048];
    bg_read_cmdline(cmdline, sizeof cmdline);
    enum boot_reason reason = boot_reason_parse_cmdline(cmdline);

    const char *charging_quirk = getenv("GIZLET_POWER_NOT_CHARGING_IS_EXTERNAL");
    int not_charging_is_external = charging_quirk && strcmp(charging_quirk, "1") == 0;
    long boot_low_uv = critical_parse_uv(getenv("GIZLET_BOOT_LOW_UV"));

    struct power_state ps;
    read_power_state(not_charging_is_external, &ps);

    int confirm_needed = 0;
    enum bg_mode mode = bg_decide_initial(reason, &ps, boot_low_uv, &confirm_needed);
    if (confirm_needed) {
        for (int s = 1; s < BG_LOW_CONFIRM_SAMPLES; s++) {
            usleep(BG_LOW_SAMPLE_INTERVAL_MS * 1000);
            read_power_state(not_charging_is_external, &ps);
            if (ps.external) {
                mode = (reason == BOOT_REASON_CHARGER) ? BG_MODE_CHARGING : BG_MODE_NORMAL;
                break;
            }
            if (!bg_is_low_battery(&ps, boot_low_uv)) {
                mode = BG_MODE_NORMAL;
                break;
            }
        }
    }

    if (check_only) {
        const char *mname = mode == BG_MODE_CHARGING      ? "charging"
                            : mode == BG_MODE_LOW_BATTERY ? "low_battery"
                                                          : "normal";
        printf("boot_guard mode=%s reason=%s present=%d ext=%d pct=%d uv=%ld\n", mname, boot_reason_name(reason),
               ps.battery_present, ps.external, ps.percent, ps.voltage_uv);
        return 0;
    }

    if (mode == BG_MODE_NORMAL) {
        bg_set_cpufreq_governor("schedutil");
        touch_stamp(stamp);
        say_guard("reason=%s battery=%d%% (%ld mV) ext=%d -> boot", boot_reason_name(reason), ps.percent,
                  ps.voltage_uv >= 0 ? ps.voltage_uv / 1000L : -1L, ps.external);
        return 0;
    }

    int fb_lock = acquire_fb_lock();
    if (fb_lock == -2) {
        say_guard("framebuffer busy (boot splash active); skipping");
        return 0;
    }

    struct sigaction action = {.sa_handler = on_signal};
    sigemptyset(&action.sa_mask);
    sigaction(SIGTERM, &action, NULL);
    sigaction(SIGINT, &action, NULL);
    sigaction(SIGHUP, &action, NULL);
    signal(SIGPIPE, SIG_IGN);

    bg_set_cpufreq_governor("powersave");
    say_guard("entering %s mode (reason=%s battery=%d%% %ld mV ext=%d)",
              mode == BG_MODE_CHARGING ? "offline-charging" : "low-battery", boot_reason_name(reason), ps.percent,
              ps.voltage_uv >= 0 ? ps.voltage_uv / 1000L : -1L, ps.external);

    char bl_dir[256] = {0};
    int has_bl = bg_find_backlight(bl_dir, sizeof bl_dir);
    int max_bl = has_bl ? battery_read_int(bl_dir, "max_brightness") : -1;
    int saved_bl = has_bl ? battery_read_int(bl_dir, "brightness") : -1;

    /* Immediately dim the panel on low battery before touching the framebuffer. */
    bool bl_is_on = false;
    int cur_bl_level = -1;
    if (has_bl && mode == BG_MODE_LOW_BATTERY) {
        int dim = bg_backlight_level(max_bl, saved_bl, BG_LOW_BACKLIGHT_PCT);
        if (dim > 0) {
            bg_write_int(bl_dir, "bl_power", 0);
            bg_write_int(bl_dir, "brightness", dim);
            cur_bl_level = dim;
            bl_is_on = true;
        }
    }

    struct framebuffer fb = {0};
    struct canvas canvas = {0};
    struct console console = {.fd = -1};
    bool has_fb = false;
    if (wait_for_framebuffer() && open_framebuffer(&fb)) {
        canvas.px = calloc((size_t)fb.w * (size_t)fb.h, sizeof(uint32_t));
        if (canvas.px) {
            canvas.w = fb.w;
            canvas.h = fb.h;
            has_fb = true;
            take_console(&console);
            clear_framebuffer(&fb);
        } else {
            munmap(fb.map, fb.map_len);
            close(fb.fd);
        }
    }

    struct bg_inputs inputs = {0};
    bool initial_pressed = false;
    bg_inputs_rescan(&inputs, &initial_pressed);

    long long t0 = now_ms();
    long long last_power_ms = t0;
    long long last_rescan_ms = t0;
    long long next_frame_ms = t0;
    struct bg_state st;
    bg_init(&st, mode, reason, boot_low_uv, t0, &ps);

    enum bg_action act = BG_ACT_CONTINUE;

    for (;;) {
        long long t = now_ms();
        bool pressed = initial_pressed;
        bool released = false;
        bool pwr_down = false;
        initial_pressed = false;

        if (t - last_rescan_ms >= 2000LL) {
            bg_inputs_rescan(&inputs, &pressed);
            last_rescan_ms = t;
        }
        bg_inputs_drain(&inputs, &pressed, &released, &pwr_down);

        if (pressed || released || t - last_power_ms >= BG_POWER_REFRESH_MS) {
            read_power_state(not_charging_is_external, &ps);
            last_power_ms = t;
        }

        act = bg_step(&st, t, &ps, pressed, released, pwr_down);
        if (act != BG_ACT_CONTINUE || signalled) break;

        if (st.screen_on) {
            if (has_fb) {
                struct bg_render_params rp = {
                    .mode = st.mode,
                    .percent = st.percent,
                    .is_full = st.is_full,
                    .fade_alpha = st.fade_alpha,
                    .hold_progress = st.hold_progress,
                    .anim_sec = st.anim_sec,
                };
                bg_render_frame(&canvas, &rp);
                struct rect full = {0, 0, fb.w, fb.h};
                copy_out(&fb, &canvas, &full, 1);
            }
            if (has_bl) {
                int target = bg_backlight_level(max_bl, saved_bl, st.backlight_pct);
                if (!bl_is_on || target != cur_bl_level) {
                    bg_write_int(bl_dir, "bl_power", 0);
                    if (target > 0) bg_write_int(bl_dir, "brightness", target);
                    bl_is_on = true;
                    cur_bl_level = target;
                }
            }
        } else if (bl_is_on) {
            if (has_fb) clear_framebuffer(&fb);
            if (has_bl) {
                bg_write_int(bl_dir, "bl_power", 4);
                bg_write_int(bl_dir, "brightness", 0);
            }
            bl_is_on = false;
            cur_bl_level = 0;
        }

        int wait_ms = st.poll_timeout_ms;
        if (st.screen_on) {
            long long now2 = now_ms();
            next_frame_ms = next_frame_ms + 33LL > now2 ? next_frame_ms + 33LL : now2 + 33LL;
            long long rem = next_frame_ms - now2;
            wait_ms = rem < 1 ? 1 : (rem > 33 ? 33 : (int)rem);
        } else {
            next_frame_ms = now_ms();
        }
        struct pollfd pfds[BG_MAX_INPUTS];
        for (int i = 0; i < inputs.count; i++) {
            pfds[i] = (struct pollfd){.fd = inputs.devs[i].fd, .events = POLLIN};
        }
        if (inputs.count > 0) {
            int pr = poll(pfds, (nfds_t)inputs.count, wait_ms);
            if (pr < 0 && errno != EINTR) usleep(10000);
        } else {
            usleep((useconds_t)wait_ms * 1000U);
        }
    }

    bg_inputs_close_all(&inputs);

    if (act == BG_ACT_POWER_OFF && !signalled) {
        if (has_fb) clear_framebuffer(&fb);
        if (has_bl) {
            bg_write_int(bl_dir, "bl_power", 4);
            bg_write_int(bl_dir, "brightness", 0);
        }
        usleep(30000);
        release_console(&console);
        if (has_fb) {
            munmap(fb.map, fb.map_len);
            close(fb.fd);
            free(canvas.px);
        }
        if (fb_lock >= 0) close(fb_lock);
        if (reason == BOOT_REASON_REBOOT) bg_clear_reboot_flag();
        say_guard("powering off (mode=%s battery=%d%% %ld mV ext=%d)",
                  st.mode == BG_MODE_LOW_BATTERY ? "low-battery" : "unplugged", ps.percent,
                  ps.voltage_uv >= 0 ? ps.voltage_uv / 1000L : -1L, ps.external);
        sync();
        reboot(RB_POWER_OFF);
        _exit(0);
    }

    if (has_fb) clear_framebuffer(&fb);
    if (has_bl) {
        bg_write_int(bl_dir, "bl_power", 0);
        if (saved_bl > 0) bg_write_int(bl_dir, "brightness", saved_bl);
    }
    release_console(&console);
    if (has_fb) {
        munmap(fb.map, fb.map_len);
        close(fb.fd);
        free(canvas.px);
    }
    bg_set_cpufreq_governor("schedutil");
    if (!signalled) touch_stamp(stamp);
    if (fb_lock >= 0) close(fb_lock);
    say_guard("%s; continuing normal boot", signalled ? "interrupted by signal" : "power key held");
    return 0;
}

int main(int argc, char **argv) {
    if (argc >= 2 && !strcmp(argv[1], "--boot-guard")) {
        if (argc == 2) return run_boot_guard(false);
        if (argc == 3 && !strcmp(argv[2], "--check")) return run_boot_guard(true);
        fputs("usage: gizlet-splash --boot-guard [--check]\n", stderr);
        return 2;
    }
    if (argc == 2 && (!strcmp(argv[1], "stop") || !strcmp(argv[1], "finish")))
        return send_command(argv[1], true);
    if (argc == 2 && !strcmp(argv[1], "keepalive"))
        return send_command("keepalive", false);
    if (argc >= 3 && !strcmp(argv[1], "status")) {
        char cmd[TL_COMMAND_MAX];
        size_t pos = (size_t)snprintf(cmd, sizeof(cmd), "status");
        for (int i = 2; i < argc && pos + 2 < sizeof(cmd); i++) {
            cmd[pos++] = ' ';
            size_t n = strlen(argv[i]);
            if (pos + n >= sizeof(cmd))
                n = sizeof(cmd) - pos - 1;
            memcpy(cmd + pos, argv[i], n);
            pos += n;
        }
        cmd[pos] = '\0';
        return send_command(cmd, false);
    }
    if (argc != 1) {
        fputs("usage: gizlet-splash [--boot-guard [--check] | stop | finish | keepalive | status MESSAGE...]\n",
              stderr);
        return 2;
    }
    return run();
}
