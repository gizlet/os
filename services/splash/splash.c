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
#include <errno.h>
#include <fcntl.h>
#include <linux/fb.h>
#include <linux/kd.h>
#include <poll.h>
#include <signal.h>
#include <stdarg.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <time.h>
#include <unistd.h>

#include "render.h"
#include "timeline.h"

#define SOCKET_PATH "/run/gizlet-splash.sock"
#define FB_PATH "/dev/fb0"
#define DRM_PATH "/dev/dri/card0"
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
#define SPLASH_DRM_GETRESOURCES _IOWR('d', 0xA0, struct splash_drm_card_res)
#define SPLASH_DRM_GETCRTC _IOWR('d', 0xA1, struct splash_drm_crtc)

/* The refresh rate of the active CRTC, or 0. Asked once, before the first
 * frame, while the screen is still black. */
static unsigned refresh_rate(void) {
    int fd = open(DRM_PATH, O_RDWR | O_CLOEXEC);
    if (fd < 0)
        return 0;
    unsigned rate = 0;
    uint32_t crtcs[16];
    struct splash_drm_card_res res = {0};
    if (ioctl(fd, SPLASH_DRM_GETRESOURCES, &res) == 0 && res.count_crtcs > 0 && res.count_crtcs <= 16) {
        uint32_t count = res.count_crtcs;
        memset(&res, 0, sizeof(res));
        res.count_crtcs = count;
        res.crtc_id_ptr = (uint64_t)(uintptr_t)crtcs;
        if (ioctl(fd, SPLASH_DRM_GETRESOURCES, &res) == 0 && res.count_crtcs == count) {
            for (uint32_t i = 0; i < count && !rate; i++) {
                struct splash_drm_crtc crtc = {.crtc_id = crtcs[i]};
                if (ioctl(fd, SPLASH_DRM_GETCRTC, &crtc) == 0 && crtc.mode_valid && crtc.mode.htotal &&
                    crtc.mode.vtotal) {
                    rate = crtc.mode.vrefresh;
                    if (!rate)
                        rate = (unsigned)((crtc.mode.clock * 1000.0) / (crtc.mode.htotal * (double)crtc.mode.vtotal) + 0.5);
                }
            }
        }
    }
    close(fd);
    return rate;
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
        if (access("/sys/class/drm/card0", F_OK) != 0)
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

    /* The socket first: a stop sent from now on reaches the splash. */
    struct server sv = {.listener = listen_socket()};
    notify_ready();
    if (!wait_for_framebuffer()) {
        say("no framebuffer; nothing to show");
        close_server(&sv);
        return 0;
    }
    char mode[24];
    unsigned rate = refresh_rate();
    struct framebuffer fb;
    if (!open_framebuffer(&fb)) {
        close_server(&sv);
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
    free(backdrop.px);
    free(canvas.px);
    say("%s after %.2f s", ended, now() - start);
    return 0;
}

int main(int argc, char **argv) {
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
        fputs("usage: gizlet-splash [stop | finish | keepalive | status MESSAGE...]\n", stderr);
        return 2;
    }
    return run();
}
