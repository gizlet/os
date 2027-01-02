/*
 * gizlet-power [CONFIG]: puts the device to sleep (suspend to RAM) when it is
 * idle, on a press of the power key, or on SIGUSR1 (the launcher's Sleep).
 *
 * Every input device with buttons or axes is read alongside its other
 * readers. After `sleep_after` seconds without input on battery, or
 * `sleep_after_charging` seconds on external power (CONFIG, by default
 * /data/device/settings/power.ini, which the launcher writes; 0 is never,
 * 300 on battery and never on external power when unset) the
 * device sleeps; 15 s before that the screen dims, and any input brings the
 * brightness back. Plugging in or unplugging the charger counts as use.
 *
 * - Sleep waits until every control is released (buttons up, sticks back at
 *   rest), so no app is left seeing one held. The backlight turns off and
 *   the input devices are grabbed, so the press that wakes the device reaches
 *   no app; the grab is released a second after waking, once every button is
 *   up.
 * - When the kernel cannot sleep, the screen stays off instead, and a button
 *   press turns it on again. Sticks do not wake it.
 *
 * Apps hold the device through /run/gizlet/power.sock (lease.h): awake, with
 * the idle timer stopped, or with the backlight off and the inputs left to
 * them while they play, such as an audio app with its screen locked. A lease
 * lasts as long as its connection, so an app that exits or crashes gives the
 * device back to the timer. A nearly empty battery ends every lease.
 *
 * While something plays in the background (a `playing` lease, held by the
 * system UI service for the current media session), the device does not
 * sleep: idle, the power key and Sleep turn the screen off instead, a button
 * press or the power key lights it again, and volume keys keep working with
 * the screen off. While only an `inhibit-sleep` lease is held (such as a
 * systemd-logind `sleep` inhibitor for active SSH), idle turns the screen off
 * to save backlight power while keeping CPU and network awake, whereas the
 * power key and Sleep still suspend immediately. Once all inhibitors clear
 * while the screen is off, the device sleeps INHIBIT_GRACE_MS later.
 *
 * It runs on the system, not in the launcher, so the timer also runs while an
 * app has the screen. The file is read again whenever it changes.
 */
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <linux/input.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>
#include <sys/ioctl.h>
#include <sys/reboot.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#include "battery.h"
#include "critical.h"
#include "idle.h"
#include "lease.h"

#define MAX_DEVICES 32
#define MAX_CLIENTS 24
/* Reserve slots for root system daemons so apps cannot crowd them out. */
#define MAX_NONROOT_CLIENTS 16
/* recv() calls per client in one pass of the loop: 4 KiB. */
#define CLIENT_READS 16
#define SOCKET_PATH "/run/gizlet/power.sock"
#define DIM_SECONDS 15
#define DEFAULT_SLEEP_AFTER 300
#define RESCAN_MS 2000
/* After waking, input is ignored this long: the power key's own press and
 * release arrive as the device resumes. */
#define SETTLE_MS 1000
/* How often a pending sleep checks whether the controls are released, and how
 * long it waits for sticks: one whose rest was guessed wrong must not keep the
 * device awake, and a stick still held is replayed when the grab ends
 * (resync). Buttons report their state exactly, so it always waits for
 * them. */
#define PENDING_MS 50
#define PENDING_LIMIT_MS 10000
/* With the screen off for playback or an inhibitor, how long after it ends the device sleeps. */
#define INHIBIT_GRACE_MS 60000
/* Minimum interval between repeated poweroff attempts if systemd has not stopped us yet. */
#define POWEROFF_RETRY_MS 30000
#define BITS(n) (((n) + 7) / 8)

struct device {
    int fd;
    char name[32];
    unsigned char abs[BITS(ABS_CNT)];
    struct input_absinfo info[ABS_CNT];
    int last[ABS_CNT];
    /* Where each axis rests (idle_axis_rest). */
    int rest[ABS_CNT];
    /* Each axis's value when the inputs were grabbed: what other readers saw. */
    int seen[ABS_CNT];
    /* Only volume keys: not grabbed, and not use, with the screen off for playback. */
    int volume_only;
};

static struct device devices[MAX_DEVICES];
static int ndevices;
static char backlight[256];
static enum screen_state screen = SCREEN_ON;
static int saved_brightness = -1;
static int grabbed;
static volatile sig_atomic_t stopping, sleep_requested;
/* Root requested waking an externally blanked/inhibit-dark screen via power.sock. */
static int wake_requested;
/* The screen is off because playback or a sleep inhibitor kept the device up. */
static int inhibit_dark;
/* Volume-only devices are currently left ungrabbed while `grabbed` is set. */
static int volume_keys_open;
/* The battery is nearly empty: leases and `playing` are ignored until it is not. */
static int battery_low;

static int held_playing(void);

/* Apps holding a lease, each on its own connection. */
struct client {
    int fd;
    uid_t uid;
    enum lease lease;
    int playing;
    int watch_screen;
    char line[64];
    size_t len;
};

static struct client clients[MAX_CLIENTS];
static int nclients;
static int listen_fd = -1;
/* The backlight is off for a lease, with the screen otherwise on. */
static int blanked;
static int blank_brightness = -1;

static long long now_ms(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return (long long)t.tv_sec * 1000 + t.tv_nsec / 1000000;
}

static int test_bit(const unsigned char *bits, int n) {
    return (bits[n / 8] >> (n % 8)) & 1;
}

static int read_long(const char *dir, const char *file, long *out) {
    char path[320], buf[48];
    snprintf(path, sizeof path, "%s/%s", dir, file);
    int fd = open(path, O_RDONLY | O_CLOEXEC);
    if (fd < 0) return 0;
    ssize_t n = read(fd, buf, sizeof buf - 1);
    close(fd);
    if (n <= 0) return 0;
    buf[n] = 0;
    char *end = NULL;
    errno = 0;
    long v = strtol(buf, &end, 10);
    if (errno != 0 || end == buf) return 0;
    while (*end == ' ' || *end == '\t' || *end == '\r' || *end == '\n') end++;
    if (*end != '\0') return 0;
    *out = v;
    return 1;
}

static int read_int(const char *dir, const char *file) {
    long v = 0;
    return read_long(dir, file, &v) ? (int)v : -1;
}

static void write_int(const char *dir, const char *file, int value) {
    char path[320], buf[32];
    snprintf(path, sizeof path, "%s/%s", dir, file);
    int fd = open(path, O_WRONLY | O_CLOEXEC);
    if (fd < 0) return;
    int n = snprintf(buf, sizeof buf, "%d\n", value);
    if (write(fd, buf, n) != n) fprintf(stderr, "gizlet-power: cannot write %s: %s\n", path, strerror(errno));
    close(fd);
}

/* The first backlight in name order. */
static int find_backlight(void) {
    struct dirent **names;
    int n = scandir("/sys/class/backlight", &names, NULL, alphasort);
    if (n < 0) return 0;
    int found = 0;
    for (int i = 0; i < n; i++) {
        if (!found && names[i]->d_name[0] != '.') {
            snprintf(backlight, sizeof backlight, "/sys/class/backlight/%.200s", names[i]->d_name);
            found = 1;
        }
        free(names[i]);
    }
    free(names);
    return found;
}

/* sleep_after (on battery) or sleep_after_charging (on EXTERNAL power; never
 * without it) from CONFIG, reread only when the file changes. */
static int sleep_after_seconds(const char *config, int external) {
    static struct timespec seen = {-1, 0};
    static int battery = DEFAULT_SLEEP_AFTER, charging = 0;
    struct stat st;
    if (stat(config, &st) != 0) {
        battery = DEFAULT_SLEEP_AFTER;
        charging = 0;
        seen.tv_sec = -1;
        return external ? charging : battery;
    }
    if (st.st_mtim.tv_sec != seen.tv_sec || st.st_mtim.tv_nsec != seen.tv_nsec) {
        seen = st.st_mtim;
        int found = -1, ac = -1;
        FILE *f = fopen(config, "re");
        if (f) {
            char line[128];
            while (fgets(line, sizeof line, f)) {
                int v;
                if (sscanf(line, " sleep_after = %d", &v) == 1 && v >= 0) found = v;
                if (sscanf(line, " sleep_after_charging = %d", &v) == 1 && v >= 0) ac = v;
            }
            fclose(f);
        }
        battery = found >= 0 ? found : DEFAULT_SLEEP_AFTER;
        charging = ac >= 0 ? ac : 0;
        printf("gizlet-power: sleep after %d s on battery, %d s on external power (0 is never)\n", battery, charging);
        fflush(stdout);
    }
    return external ? charging : battery;
}

/* Tells every reader of D where its axes are now, if they moved while it was
 * grabbed (idle_resync). Readers that cache axis values from events, such as
 * the launcher, would otherwise keep a stick held that was let go. */
static void resync(struct device *d) {
    struct input_event ev[2 * ABS_CNT + 2];
    int n = 0, second[ABS_CNT], moved = 0;
    for (int a = 0; a < ABS_CNT; a++) {
        struct input_absinfo now;
        int values[2];
        second[a] = INT_MIN;
        if (!test_bit(d->abs, a) || ioctl(d->fd, EVIOCGABS(a), &now) < 0 || !idle_resync(d->seen[a], now.value, values)) continue;
        ev[n++] = (struct input_event){.type = EV_ABS, .code = a, .value = values[0]};
        second[a] = values[1];
        moved = 1;
    }
    if (!moved) return;
    ev[n++] = (struct input_event){.type = EV_SYN, .code = SYN_REPORT};
    for (int a = 0; a < ABS_CNT; a++) {
        if (second[a] != INT_MIN) ev[n++] = (struct input_event){.type = EV_ABS, .code = a, .value = second[a]};
    }
    ev[n++] = (struct input_event){.type = EV_SYN, .code = SYN_REPORT};
    if (write(d->fd, ev, n * sizeof ev[0]) < 0) fprintf(stderr, "gizlet-power: cannot resync %s: %s\n", d->name, strerror(errno));
}

static int allow_volume_keys(void) {
    return inhibit_dark && held_playing();
}

static void grab(int on) {
    int leave_vol = on && allow_volume_keys();
    for (int i = 0; i < ndevices; i++) {
        struct device *d = &devices[i];
        if (leave_vol && d->volume_only) continue;
        if (on) {
            for (int a = 0; a < ABS_CNT; a++) {
                struct input_absinfo now;
                if (test_bit(d->abs, a) && ioctl(d->fd, EVIOCGABS(a), &now) >= 0) d->seen[a] = now.value;
            }
        }
        ioctl(d->fd, EVIOCGRAB, on);
        if (!on) resync(d);
    }
    grabbed = on;
    volume_keys_open = leave_vol;
}

static void sync_volume_grab(void) {
    if (!grabbed) return;
    int want_open = allow_volume_keys();
    if (want_open == volume_keys_open) return;
    for (int i = 0; i < ndevices; i++) {
        if (devices[i].volume_only) ioctl(devices[i].fd, EVIOCGRAB, want_open ? 0 : 1);
    }
    volume_keys_open = want_open;
}

static int is_gamepad_led_name(const char *name) {
    const char *colon = strchr(name, ':');
    if (!colon) return 0;
    const char *func = colon + 1;
    return strcmp(func, "gamepad") == 0 || strncmp(func, "gamepad-", 8) == 0;
}

/* Turns off autonomous gamepad RGB LEDs (names matching *:gamepad or
 * *:gamepad-* backed by device/effect, i.e. leds-anbernic-h700) before suspend
 * or screen-off; gizlet-system-ui restores the configured effect on wake.
 * Non-effect gamepad LEDs (e.g. A133/RK3326) are owned directly by apps and
 * are not cleared here because gizlet-system-ui does not restore them. */
static void rgb_leds_off(void) {
    DIR *dir = opendir("/sys/class/leds");
    if (!dir) return;
    struct dirent *ent;
    while ((ent = readdir(dir)) != NULL) {
        if (!is_gamepad_led_name(ent->d_name)) continue;
        char effect_path[PATH_MAX];
        int elen = snprintf(effect_path, sizeof effect_path,
                            "/sys/class/leds/%s/device/effect", ent->d_name);
        if (elen < 0 || (size_t)elen >= sizeof effect_path) continue;
        if (access(effect_path, F_OK) != 0) continue;
        char path[PATH_MAX];
        int len = snprintf(path, sizeof path, "/sys/class/leds/%s/brightness", ent->d_name);
        if (len < 0 || (size_t)len >= sizeof path) continue;
        int fd = open(path, O_WRONLY | O_CLOEXEC);
        if (fd < 0) continue;
        ssize_t n = write(fd, "0\n", 2);
        (void)n;
        close(fd);
    }
    closedir(dir);
}

static void notify_screen(const char *line) {
    size_t len = strlen(line);
    for (int i = 0; i < nclients; i++) {
        if (!clients[i].watch_screen) continue;
        send(clients[i].fd, line, len, MSG_NOSIGNAL | MSG_DONTWAIT);
    }
}

static void set_screen(enum screen_state next) {
    if (next != SCREEN_OFF) inhibit_dark = 0;
    if (next == screen) return;
    enum screen_state prev = screen;
    int was_blanked = blanked;
    if (screen == SCREEN_ON) saved_brightness = blanked ? blank_brightness : read_int(backlight, "brightness");
    /* Whatever the lease asked of the backlight is redone after this. */
    blanked = 0;
    int max = read_int(backlight, "max_brightness");
    if (next == SCREEN_ON) {
        write_int(backlight, "bl_power", 0);
        if (saved_brightness > 0) write_int(backlight, "brightness", saved_brightness);
        if (prev == SCREEN_OFF || was_blanked) notify_screen("screen-on\n");
    } else if (next == SCREEN_DIM) {
        int dim = max > 0 ? max / 10 : 1;
        if (dim < 1) dim = 1;
        if (saved_brightness > 0 && dim > saved_brightness) dim = saved_brightness;
        write_int(backlight, "bl_power", 0);
        write_int(backlight, "brightness", dim);
    } else {
        rgb_leds_off();
        write_int(backlight, "bl_power", 4);
        write_int(backlight, "brightness", 0);
        grab(1);
        notify_screen("screen-off\n");
    }
    static const char *names[] = {"on", "dimmed", "off"};
    printf("gizlet-power: screen %s\n", names[next]);
    fflush(stdout);
    screen = next;
}

/* Turns the backlight off for a lease, or back on, without grabbing the
 * inputs: the app keeps reading them. */
static void set_blank(int on) {
    if (on == blanked) return;
    if (on) {
        blank_brightness = read_int(backlight, "brightness");
        rgb_leds_off();
        write_int(backlight, "bl_power", 4);
        write_int(backlight, "brightness", 0);
        notify_screen("screen-off\n");
    } else {
        write_int(backlight, "bl_power", 0);
        if (blank_brightness > 0) write_int(backlight, "brightness", blank_brightness);
        if (screen != SCREEN_OFF) notify_screen("screen-on\n");
    }
    blanked = on;
    printf("gizlet-power: backlight %s for an app\n", on ? "off" : "on");
    fflush(stdout);
}

/* The socket apps connect to, at GIZLET_POWER_SOCKET or SOCKET_PATH. Every
 * user may connect: any app may need the screen off while it plays. */
static void open_socket(void) {
    const char *path = getenv("GIZLET_POWER_SOCKET");
    if (!path || !*path) {
        path = SOCKET_PATH;
        mkdir("/run/gizlet", 0755);
    }
    struct sockaddr_un addr = {.sun_family = AF_UNIX};
    if (strlen(path) >= sizeof addr.sun_path) return;
    strcpy(addr.sun_path, path);
    int fd = socket(AF_UNIX, SOCK_STREAM | SOCK_NONBLOCK | SOCK_CLOEXEC, 0);
    if (fd < 0) return;
    unlink(path);
    if (bind(fd, (struct sockaddr *)&addr, sizeof addr) != 0 || chmod(path, 0666) != 0 || listen(fd, 16) != 0) {
        fprintf(stderr, "gizlet-power: cannot listen on %s: %s\n", path, strerror(errno));
        close(fd);
        return;
    }
    listen_fd = fd;
}

static void close_client(int i) {
    close(clients[i].fd);
    clients[i] = clients[--nclients];
}

static void accept_clients(void) {
    int fd;
    while (listen_fd >= 0 && (fd = accept4(listen_fd, NULL, NULL, SOCK_NONBLOCK | SOCK_CLOEXEC)) >= 0) {
        struct ucred cred;
        socklen_t cred_len = sizeof cred;
        uid_t uid = (uid_t)-1;
        if (getsockopt(fd, SOL_SOCKET, SO_PEERCRED, &cred, &cred_len) == 0 && cred_len == sizeof cred) {
            uid = cred.uid;
        }
        if (nclients == MAX_CLIENTS) {
            close(fd);
            continue;
        }
        if (uid != 0) {
            int nonroot = 0;
            for (int i = 0; i < nclients; i++) {
                if (clients[i].uid != 0) nonroot++;
            }
            if (nonroot >= MAX_NONROOT_CLIENTS) {
                close(fd);
                continue;
            }
        }
        clients[nclients++] = (struct client){.fd = fd, .uid = uid, .lease = LEASE_NONE};
    }
}

/* Sends LINE to the clients whose lease LEASE_FILTER accepts. */
static void notify(const char *line, int (*lease_filter)(enum lease)) {
    for (int i = 0; i < nclients; i++) {
        if (lease_filter && !lease_filter(clients[i].lease)) continue;
        send(clients[i].fd, line, strlen(line), MSG_NOSIGNAL | MSG_DONTWAIT);
    }
}

/* Reads what client I sent, at most CLIENT_READS buffers a pass, so a client
 * that never stops writing cannot hold the loop away from the power key, the
 * battery and the other clients; poll() reports the rest on the next pass.
 * False when it hung up. */
static int read_client(int i) {
    struct client *c = &clients[i];
    char buf[256];
    ssize_t n = 0;
    for (int reads = 0; reads < CLIENT_READS && (n = recv(c->fd, buf, sizeof buf, MSG_DONTWAIT)) > 0; reads++) {
        for (ssize_t k = 0; k < n; k++) {
            if (buf[k] != '\n') {
                /* An overlong line is dropped whole. */
                if (c->len < sizeof c->line - 1) c->line[c->len] = buf[k];
                c->len++;
                continue;
            }
            if (c->len < sizeof c->line) {
                c->line[c->len] = 0;
                enum request r = lease_parse(c->line);
                if (r == REQUEST_SLEEP && lease_request_allowed(r, c->uid == 0)) sleep_requested = 1;
                if (r == REQUEST_SCREEN_ON && c->uid == 0 && c->lease == LEASE_NONE) wake_requested = 1;
                if (r == REQUEST_WATCH_SCREEN) {
                    c->watch_screen = 1;
                    const char *state = (screen == SCREEN_OFF || blanked) ? "screen-off\n" : "screen-on\n";
                    send(c->fd, state, strlen(state), MSG_NOSIGNAL | MSG_DONTWAIT);
                }
                enum lease next_lease = lease_apply(c->lease, r);
                if (battery_low && lease_inhibits_deep_sleep(next_lease)) {
                    if (next_lease != c->lease) {
                        send(c->fd, "battery-low\n", 12, MSG_NOSIGNAL | MSG_DONTWAIT);
                    }
                    c->lease = LEASE_NONE;
                } else {
                    c->lease = next_lease;
                }
                c->playing = lease_playing_apply(c->playing, r) && !battery_low;
            }
            c->len = 0;
        }
    }
    return !(n == 0 || (n < 0 && errno != EAGAIN && errno != EINTR));
}

static int held_playing(void) {
    for (int i = 0; i < nclients; i++) {
        if (clients[i].playing) return 1;
    }
    return 0;
}

static enum lease held_lease(void) {
    enum lease l = LEASE_NONE;
    for (int i = 0; i < nclients; i++) l = lease_combine(l, clients[i].lease);
    return l;
}

/* Ends active leases, flushes filesystems, and initiates a clean poweroff. */
static void request_poweroff(const struct power_state *ps) {
    for (int i = 0; i < nclients; i++) {
        if (!lease_inhibits_deep_sleep(clients[i].lease) && !clients[i].playing) continue;
        send(clients[i].fd, "battery-low\n", 12, MSG_NOSIGNAL | MSG_DONTWAIT);
        clients[i].lease = LEASE_NONE;
        clients[i].playing = 0;
    }
    printf("gizlet-power: critical battery (%d%%, %ld mV, level=%s); powering off\n", ps->percent,
           ps->voltage_uv >= 0 ? ps->voltage_uv / 1000 : -1L, ps->level[0] ? ps->level : "none");
    fflush(stdout);
    sync();
    pid_t pid = fork();
    if (pid == 0) {
        execl("/usr/bin/systemctl", "systemctl", "poweroff", "--no-block", (char *)NULL);
        execl("/bin/systemctl", "systemctl", "poweroff", "--no-block", (char *)NULL);
        _exit(127);
    }
    int need_fallback = 1;
    if (pid > 0) {
        int status = 0;
        pid_t w;
        while ((w = waitpid(pid, &status, 0)) < 0 && errno == EINTR) {}
        if (stopping) {
            need_fallback = 0;
        } else if (w == pid) {
            if (WIFEXITED(status) && WEXITSTATUS(status) == 0) {
                need_fallback = 0;
            } else if (WIFSIGNALED(status) && (WTERMSIG(status) == SIGTERM || WTERMSIG(status) == SIGKILL)) {
                need_fallback = 0;
            }
        }
    } else if (stopping) {
        need_fallback = 0;
    }
    if (need_fallback && !stopping) {
        fprintf(stderr, "gizlet-power: systemctl poweroff failed; forcing kernel poweroff\n");
        sync();
        reboot(RB_POWER_OFF);
    }
}

/* Whether a button was pressed since the inputs were grabbed. The events are
 * read and dropped: no app sees them. */
static int pressed_while_grabbed(void) {
    int pressed = 0;
    for (int i = 0; i < ndevices; i++) {
        struct input_event ev[64];
        ssize_t len;
        while ((len = read(devices[i].fd, ev, sizeof ev)) > 0) {
            for (size_t k = 0; k < (size_t)len / sizeof ev[0]; k++) pressed |= ev[k].type == EV_KEY && ev[k].value == 1;
        }
    }
    return pressed;
}

enum suspend_result { SUSPEND_FAILED, SUSPEND_SLEPT, SUSPEND_CANCELLED };

/* Turns the screen off and suspends to RAM; returns once the device wakes.
 * A press or a kernel wakeup event while it gets ready (sync can take
 * seconds) cancels it, through /sys/power/wakeup_count. When it cannot
 * sleep, the screen stays off. */
static enum suspend_result suspend(void) {
    /* Reading blocks while a wakeup event is in progress. */
    char count[32];
    ssize_t count_len = -1;
    int cfd = open("/sys/power/wakeup_count", O_RDONLY | O_CLOEXEC);
    if (cfd >= 0) {
        count_len = read(cfd, count, sizeof count - 1);
        close(cfd);
    }
    set_screen(SCREEN_OFF);
    sync();
    int cancelled = pressed_while_grabbed();
    /* Writing the count back fails when a wakeup event came since. */
    if (!cancelled && count_len > 0) {
        cfd = open("/sys/power/wakeup_count", O_WRONLY | O_CLOEXEC);
        cancelled = cfd >= 0 && write(cfd, count, count_len) != count_len;
        if (cfd >= 0) close(cfd);
    }
    int slept = 0, err = 0;
    if (!cancelled) {
        int fd = open("/sys/power/state", O_WRONLY | O_CLOEXEC);
        slept = fd >= 0 && write(fd, "mem\n", 4) == 4;
        err = errno;
        if (fd >= 0) close(fd);
        /* The kernel gave up on a wakeup event during suspend. */
        if (!slept && err == EBUSY) cancelled = 1;
    }
    if (cancelled) {
        puts("gizlet-power: sleep cancelled by a wakeup");
    } else if (slept) {
        puts("gizlet-power: woke up");
    } else {
        fprintf(stderr, "gizlet-power: cannot sleep: %s; the screen stays off\n", strerror(err));
    }
    fflush(stdout);
    return cancelled ? SUSPEND_CANCELLED : slept ? SUSPEND_SLEPT : SUSPEND_FAILED;
}

static void close_device(int i) {
    close(devices[i].fd);
    devices[i] = devices[--ndevices];
}

/* Opens input devices with buttons or axes that are not open yet. */
static void rescan(void) {
    DIR *dir = opendir("/dev/input");
    if (!dir) return;
    struct dirent *e;
    while (ndevices < MAX_DEVICES && (e = readdir(dir))) {
        if (strncmp(e->d_name, "event", 5) != 0) continue;
        int open_already = 0;
        for (int i = 0; i < ndevices; i++) open_already |= strcmp(devices[i].name, e->d_name) == 0;
        if (open_already) continue;
        /* Writable to replay axes after a grab (resync). */
        int fd = openat(dirfd(dir), e->d_name, O_RDWR | O_NONBLOCK | O_CLOEXEC);
        if (fd < 0) fd = openat(dirfd(dir), e->d_name, O_RDONLY | O_NONBLOCK | O_CLOEXEC);
        if (fd < 0) continue;
        unsigned char types[BITS(EV_CNT)] = {0};
        /* Switches are left out: grabbing the headphone jack would hide it
         * from gizlet-audio-jack. */
        if (ioctl(fd, EVIOCGBIT(0, sizeof types), types) < 0 || !(test_bit(types, EV_KEY) || test_bit(types, EV_ABS)) ||
            test_bit(types, EV_SW)) {
            close(fd);
            continue;
        }
        struct device *d = &devices[ndevices++];
        memset(d, 0, sizeof *d);
        d->fd = fd;
        snprintf(d->name, sizeof d->name, "%.31s", e->d_name);
        unsigned char props[BITS(INPUT_PROP_CNT)] = {0};
        int direct = ioctl(fd, EVIOCGPROP(sizeof props), props) >= 0 && test_bit(props, INPUT_PROP_DIRECT);
        unsigned char raw_abs[BITS(ABS_CNT)] = {0};
        if (test_bit(types, EV_ABS) && ioctl(fd, EVIOCGBIT(EV_ABS, sizeof raw_abs), raw_abs) >= 0) {
            for (int a = 0; a < ABS_CNT; a++) {
                int multitouch = a >= ABS_MT_SLOT && a <= ABS_MT_TOOL_Y;
                if (!test_bit(raw_abs, a) || !idle_axis_trackable(direct, multitouch)) continue;
                if (ioctl(fd, EVIOCGABS(a), &d->info[a]) >= 0) {
                    int trigger = a == ABS_Z || a == ABS_RZ || a == ABS_GAS || a == ABS_BRAKE;
                    d->abs[a / 8] |= (unsigned char)(1u << (a % 8));
                    d->last[a] = d->seen[a] = d->info[a].value;
                    d->rest[a] = idle_axis_rest(trigger, d->info[a].value, d->info[a].minimum, d->info[a].maximum);
                }
            }
        }
        unsigned char keys[BITS(KEY_CNT)] = {0};
        d->volume_only = !test_bit(types, EV_ABS) && ioctl(fd, EVIOCGBIT(EV_KEY, sizeof keys), keys) >= 0 &&
                         lease_volume_only(keys, sizeof keys);
        if (grabbed && !(d->volume_only && volume_keys_open)) ioctl(fd, EVIOCGRAB, 1);
    }
    closedir(dir);
}

/* Whether a button is down on any device. */
static int any_key_down(void) {
    for (int i = 0; i < ndevices; i++) {
        unsigned char keys[BITS(KEY_CNT)] = {0};
        if (ioctl(devices[i].fd, EVIOCGKEY(sizeof keys), keys) >= 0 && idle_any_key(keys, sizeof keys)) return 1;
    }
    return 0;
}

/* Whether a control is held now: a button down, a hat off center, or a stick
 * or trigger kept away from rest. These send no events while held. */
static int controls_held(void) {
    if (any_key_down()) return 1;
    for (int i = 0; i < ndevices; i++) {
        struct device *d = &devices[i];
        for (int a = 0; a < ABS_CNT; a++) {
            struct input_absinfo now;
            if (!test_bit(d->abs, a) || ioctl(d->fd, EVIOCGABS(a), &now) < 0) continue;
            int hat = a >= ABS_HAT0X && a <= ABS_HAT3Y;
            if (idle_axis_engaged(now.value, d->rest[a], d->info[a].minimum, d->info[a].maximum, hat)) return 1;
        }
    }
    return 0;
}

/* Whether EV counts as use: a button press, a hat, or a stick or trigger moved
 * by an eighth of its range since the last use, so sensor noise does not.
 * *PRESSED is set on a press, *POWER on a press of the power key. */
static int is_activity(struct device *d, const struct input_event *ev, int *pressed, int *power) {
    if (ev->type == EV_KEY) {
        if (ev->value == 1) *pressed = 1;
        if (ev->value == 1 && ev->code == KEY_POWER) *power = 1;
        return ev->value != 0;
    }
    if (ev->type != EV_ABS || ev->code >= ABS_CNT || !test_bit(d->abs, ev->code)) return 0;
    if (ev->code >= ABS_HAT0X && ev->code <= ABS_HAT3Y) return ev->value != 0;
    int range = d->info[ev->code].maximum - d->info[ev->code].minimum;
    int moved = abs(ev->value - d->last[ev->code]);
    if (range > 0 && moved * 8 < range) return 0;
    d->last[ev->code] = ev->value;
    return 1;
}

static void on_signal(int sig) {
    if (sig == SIGUSR1) {
        sleep_requested = 1;
    } else {
        stopping = 1;
    }
}

int main(int argc, char **argv) {
    const char *config = argc > 1 ? argv[1] : "/data/device/settings/power.ini";
    if (!find_backlight()) {
        fputs("gizlet-power: no backlight\n", stderr);
        return 0;
    }
    struct sigaction sa = {.sa_handler = on_signal};
    sigaction(SIGTERM, &sa, NULL);
    sigaction(SIGINT, &sa, NULL);
    sigaction(SIGUSR1, &sa, NULL);
    open_socket();

    long long last_use = now_ms(), last_event = last_use, last_scan = 0, settle_until = 0, inhibit_ended_at = 0, ota_retry_at = 0;
    /* A sleep asked for by the power key or SIGUSR1, once every button is up
     * and every stick at rest (sticks only up to PENDING_LIMIT_MS). */
    int pending = 0;
    long long pending_since = 0;
    const char *charging_quirk = getenv("GIZLET_POWER_NOT_CHARGING_IS_EXTERNAL");
    int not_charging_is_external = charging_quirk && strcmp(charging_quirk, "1") == 0;
    struct critical_battery crit = {.critical_uv = critical_parse_uv(getenv("GIZLET_POWER_CRITICAL_UV"))};
    int poweroff_sent = 0;
    long long poweroff_sent_at = 0;
    struct power_state ps;
    read_power_state(not_charging_is_external, &ps);
    struct external_debounce ext_deb = {.stable = ps.external, .pending = ps.external};
    int external = ext_deb.stable;
    printf("gizlet-power: on %s\n", external ? "external power" : "battery");
    if (crit.critical_uv > 0) printf("gizlet-power: critical battery voltage failsafe %ld mV\n", crit.critical_uv / 1000);
    fflush(stdout);
    while (!stopping) {
        long long t = now_ms();
        if (t - last_scan >= RESCAN_MS) {
            rescan();
            last_scan = t;
            read_power_state(not_charging_is_external, &ps);
            if (idle_debounce_external(&ext_deb, ps.external, t)) {
                external = ext_deb.stable;
                printf("gizlet-power: on %s\n", external ? "external power" : "battery");
                fflush(stdout);
                /* Plugging in or out is use: unplugging does not sleep at once. */
                if (screen != SCREEN_OFF) {
                    last_use = last_event = t;
                    set_screen(SCREEN_ON);
                }
            }
            if (ps.external) poweroff_sent = 0;
            battery_low = lease_battery_low(ps.external, ps.percent);
            if (battery_low && (lease_inhibits_deep_sleep(held_lease()) || held_playing())) {
                puts("gizlet-power: battery low; the apps' leases end");
                fflush(stdout);
                for (int i = 0; i < nclients; i++) {
                    if (!lease_inhibits_deep_sleep(clients[i].lease) && !clients[i].playing) continue;
                    send(clients[i].fd, "battery-low\n", 12, MSG_NOSIGNAL | MSG_DONTWAIT);
                    clients[i].lease = LEASE_NONE;
                    clients[i].playing = 0;
                }
            }
            if (critical_battery_update(&crit, ps.external, ps.battery_present, ps.percent,
                                        ps.level[0] ? ps.level : NULL, ps.voltage_uv) &&
                (!poweroff_sent || t - poweroff_sent_at >= POWEROFF_RETRY_MS)) {
                poweroff_sent = 1;
                poweroff_sent_at = t;
                request_poweroff(&ps);
                if (stopping) break;
            }
        }
        int seconds = sleep_after_seconds(config, external);
        enum lease hold = held_lease();
        /* An awake/screen lease holds the screen lit: no dimming and no idle
         * sleep, and the timer starts afresh when it lets go. An inhibit-sleep
         * lease still lets the screen dim and turn off to save backlight. */
        if (lease_keeps_screen_on(hold)) {
            seconds = 0;
            last_use = last_event = t;
        }
        if (sleep_requested) {
            sleep_requested = 0;
            if (!pending) pending_since = t;
            pending = 1;
        }
        if (wake_requested) {
            wake_requested = 0;
            if (screen == SCREEN_OFF) {
                inhibit_dark = 0;
                inhibit_ended_at = 0;
                ota_retry_at = 0;
                last_use = last_event = t;
                set_screen(SCREEN_ON);
            } else if (blanked && lease_takes_power_key(hold)) {
                notify("power\n", lease_takes_power_key);
            }
        }
        if (screen == SCREEN_OFF && !inhibit_dark) pending = 0;
        long long off_at = last_use + (long long)seconds * 1000;
        long long dim_at = off_at - (seconds > DIM_SECONDS * 2 ? DIM_SECONDS * 1000 : 0);
        /* What is held is only read when the device is due to dim or sleep. */
        int held = seconds && screen != SCREEN_OFF && t >= dim_at && idle_held_counts(t, last_event) && controls_held();
        /* Off, after a failed sleep, waits for a press. */
        enum screen_state next = screen == SCREEN_OFF ? SCREEN_OFF : idle_next(screen, t, &last_use, seconds, DIM_SECONDS, held);
        int idle_off = next == SCREEN_OFF && screen != SCREEN_OFF;
        int released = pending && !any_key_down() && (t - pending_since >= PENDING_LIMIT_MS || !controls_held());
        int playing = held_playing();
        int auto_blocked = lease_blocks_auto_sleep(hold, playing, battery_low);
        if (inhibit_dark) sync_volume_grab();
        if (inhibit_dark && !auto_blocked) {
            if (!inhibit_ended_at) inhibit_ended_at = t;
        } else {
            inhibit_ended_at = 0;
        }
        int grace_over = inhibit_dark && !auto_blocked &&
                         (battery_low || (inhibit_ended_at && t - inhibit_ended_at >= INHIBIT_GRACE_MS));
        if (ota_retry_at && t < ota_retry_at) {
            idle_off = 0;
            grace_over = 0;
        } else if (ota_retry_at && t >= ota_retry_at) {
            ota_retry_at = 0;
        }
        if (idle_off || released || grace_over) {
            pending = 0;
            /* Manual sleep is only kept out of deep sleep by background playback;
             * automatic idle sleep also honors inhibit-sleep / awake leases. */
            int keep_up = released ? lease_blocks_manual_sleep(playing, battery_low)
                                   : auto_blocked;
            if (keep_up) {
                if (screen != SCREEN_OFF) {
                    inhibit_dark = 1;
                    set_screen(SCREEN_OFF);
                    puts(playing ? "gizlet-power: screen off while something plays"
                                 : "gizlet-power: screen off while sleep is inhibited");
                    fflush(stdout);
                }
                continue;
            }
            int was_inhibit_dark = inhibit_dark;
            int ota_busy = 0;
            enum suspend_result r = SUSPEND_CANCELLED;
            int ota_lock = open("/run/gizlet-ota.lock", O_RDWR | O_CREAT | O_CLOEXEC, 0600);
            if (ota_lock >= 0) {
                if (flock(ota_lock, LOCK_EX | LOCK_NB) == 0) {
                    inhibit_ended_at = 0;
                    if (inhibit_dark) {
                        inhibit_dark = 0;
                        grab(1);
                    }
                    r = suspend();
                } else {
                    ota_busy = 1;
                }
                close(ota_lock);
            } else {
                inhibit_ended_at = 0;
                if (inhibit_dark) {
                    inhibit_dark = 0;
                    grab(1);
                }
                r = suspend();
            }
            if (ota_busy) {
                ota_retry_at = t + RESCAN_MS;
                if (was_inhibit_dark) {
                    inhibit_dark = 1;
                } else {
                    last_use = last_event = now_ms();
                    set_screen(SCREEN_ON);
                }
                continue;
            }
            if (r != SUSPEND_FAILED) {
                last_use = last_event = now_ms();
                /* A cancelled sleep did not resume, so nothing needs to settle. */
                if (r == SUSPEND_SLEPT) {
                    settle_until = last_use + SETTLE_MS;
                    ext_deb.active = 0;
                    last_scan = last_use - RESCAN_MS;
                }
                set_screen(SCREEN_ON);
            }
            continue;
        }
        set_screen(next);
        set_blank(lease_blanks(hold) && screen == SCREEN_ON);
        if (grabbed && screen != SCREEN_OFF && t >= settle_until && !any_key_down()) grab(0);
        off_at = last_use + (long long)seconds * 1000;
        dim_at = off_at - (seconds > DIM_SECONDS * 2 ? DIM_SECONDS * 1000 : 0);

        long long wait = RESCAN_MS;
        if (seconds && screen == SCREEN_ON && dim_at - t < wait) wait = dim_at - t;
        if (seconds && screen == SCREEN_DIM && off_at - t < wait) wait = off_at - t;
        if (pending && PENDING_MS < wait) wait = PENDING_MS;
        if (grabbed && screen != SCREEN_OFF) {
            long long grab_wait = t < settle_until ? settle_until - t : PENDING_MS;
            if (grab_wait < wait) wait = grab_wait;
        }
        if (inhibit_ended_at && INHIBIT_GRACE_MS - (t - inhibit_ended_at) < wait) wait = INHIBIT_GRACE_MS - (t - inhibit_ended_at);
        if (ota_retry_at && ota_retry_at - t < wait) wait = ota_retry_at - t;
        if (wait < 0) wait = 0;
        struct pollfd fds[MAX_DEVICES + 1 + MAX_CLIENTS];
        for (int i = 0; i < ndevices; i++) fds[i] = (struct pollfd){.fd = devices[i].fd, .events = POLLIN};
        int nfds = ndevices;
        int listen_at = nfds;
        if (listen_fd >= 0) fds[nfds++] = (struct pollfd){.fd = listen_fd, .events = POLLIN};
        int clients_at = nfds;
        for (int i = 0; i < nclients; i++) fds[nfds++] = (struct pollfd){.fd = clients[i].fd, .events = POLLIN};
        int n = poll(fds, nfds, (int)wait);
        if (n < 0 && errno != EINTR) {
            perror("gizlet-power: poll");
            break;
        }

        int had_clients = nclients;
        for (int i = had_clients - 1; i >= 0; i--) {
            if ((fds[clients_at + i].revents & (POLLIN | POLLERR | POLLHUP)) && !read_client(i)) close_client(i);
        }
        if (listen_fd >= 0 && (fds[listen_at].revents & POLLIN)) accept_clients();

        int used = 0, pressed = 0, power = 0;
        for (int i = ndevices - 1; i >= 0; i--) {
            if (!(fds[i].revents & (POLLIN | POLLERR | POLLHUP))) continue;
            struct input_event ev[64];
            ssize_t len;
            while ((len = read(devices[i].fd, ev, sizeof ev)) > 0) {
                /* Volume keys with the screen off for playback change the volume only. */
                if (volume_keys_open && devices[i].volume_only) continue;
                for (size_t k = 0; k < (size_t)len / sizeof ev[0]; k++) {
                    used |= is_activity(&devices[i], &ev[k], &pressed, &power);
                }
            }
            if (len < 0 && errno != EAGAIN && errno != EINTR) close_device(i);
        }
        t = now_ms();
        /* What woke the device is not use, nor a new press of the power key. */
        if (t < settle_until) used = pressed = power = 0;
        if (screen == SCREEN_OFF) {
            if (pressed) {
                inhibit_dark = 0;
                inhibit_ended_at = 0;
                ota_retry_at = 0;
                last_use = last_event = t;
                set_screen(SCREEN_ON);
            }
        } else {
            if (used) {
                last_use = last_event = t;
                set_screen(SCREEN_ON);
            }
            if (power && !pending) {
                if (lease_takes_power_key(held_lease())) {
                    notify("power\n", lease_takes_power_key);
                } else {
                    pending = 1;
                    pending_since = t;
                }
            }
        }
        /* The press that woke the device stays with us until it is let go. */
        if (grabbed && screen != SCREEN_OFF && t >= settle_until && !any_key_down()) grab(0);
    }
    if (grabbed) grab(0);
    set_blank(0);
    set_screen(SCREEN_ON);
    if (listen_fd >= 0) {
        const char *path = getenv("GIZLET_POWER_SOCKET");
        unlink(path && *path ? path : SOCKET_PATH);
    }
    return 0;
}
