/*
 * Gizlet OS app lifecycle and media session for Runtime 1's raylib: the
 * client side of /run/gizlet/app.sock (see gizlet_app.h, and the system UI
 * service in the launcher's src/system_ui/).
 *
 * build_raylib.sh copies this file beside platforms/rcore_drm.c, whose Gizlet
 * patch includes it at its end and calls the hooks below from InitPlatform,
 * PollInputEvents, SwapScreenBuffer and ClosePlatform. It uses rcore's CORE,
 * the patch's GizletDrmSuspend, GizletDrmResume and GizletReleaseInput, and
 * raudio's GizletAudioSetMusicVolume and GizletAudioReopen.
 *
 * Everything happens on the thread that calls raylib: the socket is
 * non-blocking, read once a frame and written without waiting; what does not
 * fit stays queued. Without the service everything still works, and the
 * connection is tried again once a second; after reconnecting, the whole
 * session is sent again.
 */

#include "gizlet_app.h"

#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <time.h>
#include <unistd.h>

#ifndef MSG_NOSIGNAL
#define MSG_NOSIGNAL 0 /* macOS, for the tests: SO_NOSIGPIPE instead */
#endif

#define GIZLET_APP_SOCKET "/run/gizlet/app.sock"
#define GIZLET_LINE_MAX 1024
#define GIZLET_TEXT_MAX 200
#define GIZLET_LIST_MAX 200
#define GIZLET_OUT_MAX (256*1024)
#define GIZLET_COMMANDS_MAX 32

void GizletAudioSetMusicVolume(float volume);
bool GizletAudioReopen(void);

static struct {
    int fd;
    double retryAt;
    char in[GIZLET_LINE_MAX];
    int inLen;
    bool skipping;
    char *out;
    int outLen;
    bool hidden;
    double lastHiddenFrame;
    /* The session, to send again after reconnecting. */
    bool started;
    unsigned int actions;
    char title[GIZLET_TEXT_MAX + 1], artist[GIZLET_TEXT_MAX + 1], album[GIZLET_TEXT_MAX + 1];
    char art[GIZLET_LINE_MAX];
    double duration;
    char *list; /* list-begin … list-end lines, or NULL */
    int current;
    int state;
    double position;
    GizletMediaCommand commands[GIZLET_COMMANDS_MAX];
    int commandHead, commandCount;
    bool otherAudio;
    float musicVolume;
    /* The audio device did not reopen on `output`: when to try again. */
    bool audioLost;
    double audioRetryAt;
} gizlet = { .fd = -1, .current = -1, .duration = -1.0, .position = -1.0, .musicVolume = 1.0f };

static double GizletNow(void)
{
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (double)ts.tv_sec + (double)ts.tv_nsec*1e-9;
}

/* TEXT without control characters, cut to MAX bytes on a UTF-8 boundary. */
static void GizletClip(char *out, const char *text, size_t max)
{
    size_t n = 0;
    if (text != NULL)
    {
        while ((text[n] != 0) && (n < max)) n++;
        /* Cut before a character that does not fit whole. */
        if (text[n] != 0) while ((n > 0) && ((((unsigned char)text[n]) & 0xc0) == 0x80)) n--;
        for (size_t i = 0; i < n; i++)
        {
            unsigned char c = (unsigned char)text[i];
            out[i] = ((c < 0x20) || (c == 0x7f))? ' ' : (char)c;
        }
    }
    out[n] = 0;
}

static void GizletDisconnect(void)
{
    if (gizlet.fd >= 0) close(gizlet.fd);
    gizlet.fd = -1;
    gizlet.inLen = 0;
    gizlet.skipping = false;
    gizlet.outLen = 0;
    gizlet.retryAt = GizletNow() + 1.0;
    gizlet.otherAudio = false;
}

static void GizletFlush(void)
{
    while ((gizlet.fd >= 0) && (gizlet.outLen > 0))
    {
        ssize_t n = send(gizlet.fd, gizlet.out, (size_t)gizlet.outLen, MSG_NOSIGNAL | MSG_DONTWAIT);
        if (n > 0)
        {
            memmove(gizlet.out, gizlet.out + n, (size_t)(gizlet.outLen - n));
            gizlet.outLen -= (int)n;
        }
        else if ((n < 0) && (errno == EINTR)) continue;
        else if ((n < 0) && ((errno == EAGAIN) || (errno == EWOULDBLOCK))) break;
        else { GizletDisconnect(); break; }
    }
}

/* Queues TEXT, whole lines. A full queue means the service stopped reading:
 * drop the connection; the session goes again after reconnecting. */
static void GizletSendRaw(const char *text)
{
    if (gizlet.fd < 0) return;
    if (gizlet.out == NULL) gizlet.out = malloc(GIZLET_OUT_MAX);
    int n = (int)strlen(text);
    if ((gizlet.out == NULL) || (gizlet.outLen + n > GIZLET_OUT_MAX)) { GizletDisconnect(); return; }
    memcpy(gizlet.out + gizlet.outLen, text, (size_t)n);
    gizlet.outLen += n;
    GizletFlush();
}

static void GizletSend(const char *word, const char *text)
{
    char line[GIZLET_LINE_MAX + 64];
    snprintf(line, sizeof(line), "%s%s%s\n", word, (text != NULL)? " " : "", (text != NULL)? text : "");
    if (strlen(line) <= GIZLET_LINE_MAX) GizletSendRaw(line);
}

static void GizletSendSeconds(const char *word, double seconds)
{
    char text[64];
    snprintf(text, sizeof(text), "%.3f", (seconds < 0.0)? 0.0 : seconds);
    GizletSend(word, text);
}

static const char *GizletStateWord(int state)
{
    return (state == GIZLET_MEDIA_PLAYING)? "playing" : (state == GIZLET_MEDIA_PAUSED)? "paused" : "stopped";
}

static void GizletSendActions(void)
{
    static const char *words[] = { "play", "pause", "next", "previous", "seek", "skipto", "stop" };
    char text[128] = "";
    for (int i = 0; i < 7; i++)
    {
        if (gizlet.actions & (1u << i))
        {
            if (text[0] != 0) strcat(text, " ");
            strcat(text, words[i]);
        }
    }
    GizletSend("commands", text);
}

static void GizletSendState(void)
{
    if (gizlet.position >= 0.0)
    {
        char text[80];
        snprintf(text, sizeof(text), "%s %.3f", GizletStateWord(gizlet.state), gizlet.position);
        GizletSend("state", text);
    }
    else GizletSend("state", GizletStateWord(gizlet.state));
}

static void GizletSendSession(void)
{
    if (!gizlet.started) return;
    GizletSendActions();
    GizletSend("title", gizlet.title);
    GizletSend("artist", gizlet.artist);
    GizletSend("album", gizlet.album);
    GizletSend("art", gizlet.art);
    /* `duration` alone: not known, so the last track's length goes. */
    if (gizlet.duration >= 0.0) GizletSendSeconds("duration", gizlet.duration);
    else GizletSend("duration", "");
    if (gizlet.list != NULL) GizletSendRaw(gizlet.list);
    char current[32];
    snprintf(current, sizeof(current), "%d", gizlet.current);
    GizletSend("current", current);
    GizletSendState();
}

static void GizletConnect(void)
{
    const char *path = getenv("GIZLET_APP_SOCKET");
    if ((path == NULL) || (path[0] == 0)) path = GIZLET_APP_SOCKET;
    gizlet.retryAt = GizletNow() + 1.0;
    struct sockaddr_un addr = { .sun_family = AF_UNIX };
    if (strlen(path) >= sizeof(addr.sun_path)) return;
    strcpy(addr.sun_path, path);
    int fd = socket(AF_UNIX, SOCK_STREAM, 0);
    if (fd < 0) return;
    if ((fcntl(fd, F_SETFD, FD_CLOEXEC) != 0) || (fcntl(fd, F_SETFL, fcntl(fd, F_GETFL) | O_NONBLOCK) != 0))
    {
        close(fd);
        return;
    }
#if defined(SO_NOSIGPIPE)
    int on = 1;
    setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &on, sizeof(on));
#endif
    if (connect(fd, (struct sockaddr *)&addr, sizeof(addr)) != 0)
    {
        close(fd);
        return;
    }
    gizlet.fd = fd;
    GizletSendSession();
}

static void GizletQueueCommand(int command, double seconds, int index)
{
    if (gizlet.commandCount == GIZLET_COMMANDS_MAX)
    {
        gizlet.commandHead = (gizlet.commandHead + 1)%GIZLET_COMMANDS_MAX;
        gizlet.commandCount--;
    }
    int slot = (gizlet.commandHead + gizlet.commandCount)%GIZLET_COMMANDS_MAX;
    gizlet.commands[slot] = (GizletMediaCommand){ command, seconds, index };
    gizlet.commandCount++;
}

static void GizletSetHidden(bool hidden)
{
    if (hidden) FLAG_SET(CORE.Window.flags, FLAG_WINDOW_HIDDEN);
    else FLAG_CLEAR(CORE.Window.flags, FLAG_WINDOW_HIDDEN);
    gizlet.hidden = hidden;
}

static void GizletHandle(const char *line)
{
    const char *arg = strchr(line, ' ');
    size_t wordLen = (arg != NULL)? (size_t)(arg - line) : strlen(line);
    if (arg != NULL) arg++;
#define GIZLET_IS(w) ((wordLen == strlen(w)) && (strncmp(line, (w), wordLen) == 0))
    if (GIZLET_IS("focus") && (arg != NULL))
    {
        if (strcmp(arg, "off") == 0)
        {
            FLAG_SET(CORE.Window.flags, FLAG_WINDOW_UNFOCUSED);
            GizletReleaseInput();
        }
        else if (strcmp(arg, "on") == 0) FLAG_CLEAR(CORE.Window.flags, FLAG_WINDOW_UNFOCUSED);
    }
    else if (GIZLET_IS("background") && (arg == NULL))
    {
        if (!gizlet.hidden && GizletDrmSuspend())
        {
            GizletReleaseInput();
            GizletSetHidden(true);
            gizlet.lastHiddenFrame = GizletNow();
        }
        if (gizlet.hidden) GizletSend("background", "ok");
    }
    else if (GIZLET_IS("foreground") && (arg == NULL))
    {
        if (gizlet.hidden && GizletDrmResume())
        {
            GizletSetHidden(false);
            FLAG_CLEAR(CORE.Window.flags, FLAG_WINDOW_UNFOCUSED);
        }
        if (!gizlet.hidden) GizletSend("foreground", "ok");
    }
    else if (GIZLET_IS("play")) GizletQueueCommand(GIZLET_CMD_PLAY, 0.0, 0);
    else if (GIZLET_IS("pause")) GizletQueueCommand(GIZLET_CMD_PAUSE, 0.0, 0);
    else if (GIZLET_IS("next")) GizletQueueCommand(GIZLET_CMD_NEXT, 0.0, 0);
    else if (GIZLET_IS("previous")) GizletQueueCommand(GIZLET_CMD_PREVIOUS, 0.0, 0);
    else if (GIZLET_IS("stop")) GizletQueueCommand(GIZLET_CMD_STOP, 0.0, 0);
    else if (GIZLET_IS("seek") && (arg != NULL)) GizletQueueCommand(GIZLET_CMD_SEEK, strtod(arg, NULL), 0);
    else if (GIZLET_IS("skipto") && (arg != NULL)) GizletQueueCommand(GIZLET_CMD_SKIPTO, 0.0, atoi(arg));
    else if (GIZLET_IS("volume") && (arg != NULL))
    {
        double v = strtod(arg, NULL);
        gizlet.musicVolume = (float)((v < 0.0)? 0.0 : (v > 1.0)? 1.0 : v);
        GizletAudioSetMusicVolume(gizlet.musicVolume);
    }
    else if (GIZLET_IS("output"))
    {
        gizlet.audioLost = !GizletAudioReopen();
        gizlet.audioRetryAt = GizletNow() + 1.0;
    }
    else if (GIZLET_IS("other-audio") && (arg != NULL)) gizlet.otherAudio = (strcmp(arg, "on") == 0);
#undef GIZLET_IS
}

static void GizletRead(void)
{
    char buf[4096];
    for (;;)
    {
        if (gizlet.fd < 0) return;
        ssize_t n = recv(gizlet.fd, buf, sizeof(buf), MSG_DONTWAIT);
        if ((n < 0) && (errno == EINTR)) continue;
        if ((n < 0) && ((errno == EAGAIN) || (errno == EWOULDBLOCK))) return;
        if (n <= 0) { GizletDisconnect(); return; }
        for (ssize_t i = 0; i < n; i++)
        {
            char c = buf[i];
            if (c == '\n')
            {
                if (!gizlet.skipping)
                {
                    if ((gizlet.inLen > 0) && (gizlet.in[gizlet.inLen - 1] == '\r')) gizlet.inLen--;
                    gizlet.in[gizlet.inLen] = 0;
                    GizletHandle(gizlet.in);
                }
                gizlet.inLen = 0;
                gizlet.skipping = false;
            }
            else if (!gizlet.skipping)
            {
                if (gizlet.inLen + 1 >= GIZLET_LINE_MAX) { gizlet.skipping = true; gizlet.inLen = 0; }
                else gizlet.in[gizlet.inLen++] = c;
            }
        }
    }
}

/* InitPlatform, once the display works. */
static void GizletAppInit(void)
{
    GizletConnect();
}

/* Every PollInputEvents. */
static void GizletAppPoll(void)
{
    if ((gizlet.fd < 0) && (GizletNow() >= gizlet.retryAt)) GizletConnect();
    GizletRead();
    GizletFlush();
    /* The new output was not ready yet: try once a second until it is. */
    if (gizlet.audioLost && (GizletNow() >= gizlet.audioRetryAt))
    {
        gizlet.audioLost = !GizletAudioReopen();
        gizlet.audioRetryAt = GizletNow() + 1.0;
    }
}

/* Whether the app is in the background, for SwapScreenBuffer and input. */
static bool GizletAppHidden(void)
{
    return gizlet.hidden;
}

/* A frame while hidden: nothing to present; keep the loop near 30 Hz so music
 * streams stay fed without spinning a core. */
static void GizletAppHiddenFrame(void)
{
    double now = GizletNow();
    double wait = gizlet.lastHiddenFrame + (1.0/30.0) - now;
    if ((wait > 0.0) && (wait < 0.1))
    {
        struct timespec ts = { 0, (long)(wait*1e9) };
        nanosleep(&ts, NULL);
        now += wait;
    }
    gizlet.lastHiddenFrame = now;
}

static void GizletAppClose(void)
{
    if (gizlet.fd >= 0)
    {
        GizletFlush();
        close(gizlet.fd);
    }
    gizlet.fd = -1;
    free(gizlet.out);
    gizlet.out = NULL;
    free(gizlet.list);
    gizlet.list = NULL;
}

GIZLET_APP_API void GizletMediaSetActions(unsigned int actions)
{
    gizlet.actions = actions & 0x7f;
    if (gizlet.started) GizletSendActions();
}

GIZLET_APP_API void GizletMediaSetInfo(const GizletMediaInfo *info)
{
    if (info == NULL) return;
    GizletClip(gizlet.title, info->title, GIZLET_TEXT_MAX);
    GizletClip(gizlet.artist, info->artist, GIZLET_TEXT_MAX);
    GizletClip(gizlet.album, info->album, GIZLET_TEXT_MAX);
    if ((info->artPath != NULL) && (info->artPath[0] == '/')) GizletClip(gizlet.art, info->artPath, GIZLET_LINE_MAX - 16);
    else gizlet.art[0] = 0;
    gizlet.duration = info->duration;
    if (!gizlet.started) return;
    GizletSend("title", gizlet.title);
    GizletSend("artist", gizlet.artist);
    GizletSend("album", gizlet.album);
    GizletSend("art", gizlet.art);
    /* `duration` alone: not known, so the last track's length goes. */
    if (gizlet.duration >= 0.0) GizletSendSeconds("duration", gizlet.duration);
    else GizletSend("duration", "");
}

GIZLET_APP_API void GizletMediaSetList(const char *heading, const GizletMediaItem *items, int count)
{
    if ((count < 0) || ((count > 0) && (items == NULL))) count = 0;
    if (count > GIZLET_LIST_MAX) count = GIZLET_LIST_MAX;
    size_t size = 64 + GIZLET_TEXT_MAX + (size_t)count*(2*GIZLET_TEXT_MAX + 16);
    char *list = malloc(size);
    if (list == NULL) return;
    char clipped[GIZLET_TEXT_MAX + 1], sub[GIZLET_TEXT_MAX + 1];
    GizletClip(clipped, heading, GIZLET_TEXT_MAX);
    size_t len = (size_t)snprintf(list, size, "list-begin %s\n", clipped);
    for (int i = 0; i < count; i++)
    {
        GizletClip(clipped, items[i].title, GIZLET_TEXT_MAX);
        GizletClip(sub, items[i].subtitle, GIZLET_TEXT_MAX);
        if (sub[0] != 0) len += (size_t)snprintf(list + len, size - len, "list-item %s\t%s\n", clipped, sub);
        else len += (size_t)snprintf(list + len, size - len, "list-item %s\n", clipped);
    }
    snprintf(list + len, size - len, "list-end\n");
    if (gizlet.started) GizletSendRaw(list);
    free(gizlet.list);
    gizlet.list = NULL;
    if (count > 0) gizlet.list = list;
    else free(list);
}

GIZLET_APP_API void GizletMediaSetCurrent(int index)
{
    gizlet.current = (index < 0)? -1 : index;
    if (!gizlet.started) return;
    char text[32];
    snprintf(text, sizeof(text), "%d", gizlet.current);
    GizletSend("current", text);
}

GIZLET_APP_API void GizletMediaSetState(int state, double position)
{
    if ((state < GIZLET_MEDIA_STOPPED) || (state > GIZLET_MEDIA_PAUSED)) return;
    bool first = !gizlet.started;
    gizlet.started = true;
    gizlet.state = state;
    gizlet.position = position;
    if (first) GizletSendSession();
    else GizletSendState();
}

GIZLET_APP_API void GizletMediaEnd(void)
{
    if (gizlet.started) GizletSend("end", NULL);
    gizlet.started = false;
    gizlet.state = GIZLET_MEDIA_STOPPED;
}

GIZLET_APP_API bool GizletMediaPollCommand(GizletMediaCommand *command)
{
    if (gizlet.commandCount == 0) return false;
    if (command != NULL) *command = gizlet.commands[gizlet.commandHead];
    gizlet.commandHead = (gizlet.commandHead + 1)%GIZLET_COMMANDS_MAX;
    gizlet.commandCount--;
    return true;
}

GIZLET_APP_API bool GizletIsOtherAudioPlaying(void)
{
    return gizlet.otherAudio;
}

GIZLET_APP_API float GizletGetMusicVolume(void)
{
    return gizlet.musicVolume;
}
