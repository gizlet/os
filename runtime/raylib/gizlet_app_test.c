/*
 * gizlet_app.c against a fake system UI service on a Unix socket, on the
 * computer running Bazel. The raylib parts it calls are stand-ins here.
 */
#include <assert.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

/* What rcore_drm.c gives gizlet_app.c. */
#define FLAG_WINDOW_HIDDEN 0x80u
#define FLAG_WINDOW_UNFOCUSED 0x800u
#define FLAG_SET(n, f) ((n) |= (f))
#define FLAG_CLEAR(n, f) ((n) &= ~(f))
static struct { struct { unsigned int flags; } Window; } CORE;
static int released, suspended, resumed, reopened;
static float musicVolume = -1.0f;
static bool canSuspend = true;
static int reopenFailures;
static void GizletReleaseInput(void) { released++; }
static bool GizletDrmSuspend(void) { suspended++; return canSuspend; }
static bool GizletDrmResume(void) { resumed++; return true; }
void GizletAudioSetMusicVolume(float volume) { musicVolume = volume; }
bool GizletAudioReopen(void) { reopened++; return reopenFailures-- <= 0; }

#include "gizlet_app.c"

static int listener;

static int Accept(void)
{
    int fd = accept(listener, NULL, NULL);
    assert(fd >= 0);
    return fd;
}

/* Everything the client sent so far. */
static const char *Received(int fd)
{
    static char text[65536];
    usleep(20000);
    ssize_t n = recv(fd, text, sizeof(text) - 1, MSG_DONTWAIT);
    text[(n > 0)? n : 0] = 0;
    return text;
}

static void Say(int fd, const char *text)
{
    assert(send(fd, text, strlen(text), 0) == (ssize_t)strlen(text));
    usleep(20000);
    GizletAppPoll();
}

int main(void)
{
    char dir[] = "/tmp/gizlet-app-test-XXXXXX";
    assert(mkdtemp(dir) != NULL);
    char path[256];
    snprintf(path, sizeof(path), "%s/app.sock", dir);
    setenv("GIZLET_APP_SOCKET", path, 1);

    /* Without the service the API works and nothing is sent. */
    GizletAppInit();
    assert(gizlet.fd < 0);
    GizletMediaSetActions(GIZLET_ACTION_PLAY | GIZLET_ACTION_PAUSE);
    assert(!GizletMediaPollCommand(NULL));
    assert(GizletGetMusicVolume() == 1.0f);

    listener = socket(AF_UNIX, SOCK_STREAM, 0);
    struct sockaddr_un addr = { .sun_family = AF_UNIX };
    strcpy(addr.sun_path, path);
    assert(bind(listener, (struct sockaddr *)&addr, sizeof(addr)) == 0);
    assert(listen(listener, 4) == 0);

    /* Connecting sends nothing until the session starts. */
    gizlet.retryAt = 0.0;
    GizletAppPoll();
    assert(gizlet.fd >= 0);
    int server = Accept();
    GizletMediaSetInfo(&(GizletMediaInfo){ .title = "城市夜跑电台", .artist = "Lofi\t24", .artPath = "/data/art.png", .duration = 0.0 });
    GizletMediaItem items[] = { { "城市夜跑电台", "Lofi" }, { "海边慢摇", NULL } };
    GizletMediaSetList("频道", items, 2);
    GizletMediaSetCurrent(0);
    assert(strcmp(Received(server), "") == 0);

    GizletMediaSetState(GIZLET_MEDIA_PLAYING, -1.0);
    const char *first = Received(server);
    assert(strcmp(first,
        "commands play pause\n"
        "title 城市夜跑电台\n"
        "artist Lofi 24\n"
        "album \n"
        "art /data/art.png\n"
        "duration 0.000\n"
        "list-begin 频道\n"
        "list-item 城市夜跑电台\tLofi\n"
        "list-item 海边慢摇\n"
        "list-end\n"
        "current 0\n"
        "state playing\n") == 0);

    /* A track of unknown length clears the last one's. */
    GizletMediaSetInfo(&(GizletMediaInfo){ .title = "海边慢摇", .duration = -1.0 });
    assert(strstr(Received(server), "\nduration \n") != NULL);
    GizletMediaSetInfo(&(GizletMediaInfo){ .title = "城市夜跑电台", .artist = "Lofi\t24", .artPath = "/data/art.png", .duration = 0.0 });
    assert(strstr(Received(server), "\nduration 0.000\n") != NULL);

    /* Later changes go one line at a time. */
    GizletMediaSetCurrent(1);
    GizletMediaSetState(GIZLET_MEDIA_PAUSED, 12.5);
    assert(strcmp(Received(server), "current 1\nstate paused 12.500\n") == 0);

    /* Commands, volume, output and other audio. */
    Say(server, "volume 0.5\nskipto 1\nseek 30.25\nplay\nother-audio on\noutput\nwhatever this is\n");
    assert(musicVolume == 0.5f && GizletGetMusicVolume() == 0.5f);
    assert(reopened == 1);
    assert(GizletIsOtherAudioPlaying());
    GizletMediaCommand c;
    assert(GizletMediaPollCommand(&c) && c.command == GIZLET_CMD_SKIPTO && c.index == 1);
    assert(GizletMediaPollCommand(&c) && c.command == GIZLET_CMD_SEEK && c.seconds == 30.25);
    assert(GizletMediaPollCommand(&c) && c.command == GIZLET_CMD_PLAY);
    assert(!GizletMediaPollCommand(&c));

    /* An output that does not open yet is tried again once a second until it does. */
    reopenFailures = 2;
    Say(server, "output\n");
    assert(reopened == 2);
    GizletAppPoll();
    assert(reopened == 2);
    usleep(1100000);
    GizletAppPoll();
    assert(reopened == 3);
    usleep(1100000);
    GizletAppPoll();
    assert(reopened == 4);
    usleep(1100000);
    GizletAppPoll();
    assert(reopened == 4);

    /* A line too long is dropped whole; the next one still counts. */
    char longLine[GIZLET_LINE_MAX + 64];
    memset(longLine, 'x', sizeof(longLine));
    memcpy(longLine, "skipto 9", 8);
    longLine[sizeof(longLine) - 2] = '\n';
    longLine[sizeof(longLine) - 1] = 0;
    Say(server, longLine);
    Say(server, "next\n");
    assert(GizletMediaPollCommand(&c) && c.command == GIZLET_CMD_NEXT);
    assert(!GizletMediaPollCommand(&c));

    /* The FN menu over the app. */
    Say(server, "focus off\n");
    assert((CORE.Window.flags & FLAG_WINDOW_UNFOCUSED) && released == 1);
    Say(server, "focus on\n");
    assert(!(CORE.Window.flags & FLAG_WINDOW_UNFOCUSED));

    /* Background and back. */
    Say(server, "background\n");
    assert(suspended == 1 && GizletAppHidden() && (CORE.Window.flags & FLAG_WINDOW_HIDDEN));
    assert(strcmp(Received(server), "background ok\n") == 0);
    Say(server, "background\n");
    assert(suspended == 1 && strcmp(Received(server), "background ok\n") == 0);
    Say(server, "foreground\n");
    GizletAppHiddenFrame();
    assert(resumed == 1 && !GizletAppHidden() && !(CORE.Window.flags & FLAG_WINDOW_HIDDEN));
    assert(strcmp(Received(server), "foreground ok\n") == 0);

    /* A display that cannot be given up: no reply, so the service ends the app. */
    canSuspend = false;
    Say(server, "background\n");
    assert(!GizletAppHidden() && strcmp(Received(server), "") == 0);

    /* After reconnecting, the whole session goes again. */
    close(server);
    usleep(20000);
    GizletAppPoll();
    assert(gizlet.fd < 0 && !GizletIsOtherAudioPlaying());
    gizlet.retryAt = 0.0;
    GizletAppPoll();
    server = Accept();
    const char *again = Received(server);
    assert(strstr(again, "list-item 海边慢摇\n") != NULL);
    assert(strstr(again, "current 1\nstate paused 12.500\n") != NULL);

    /* Removing the list, ending the session. */
    GizletMediaSetList("频道", NULL, 0);
    GizletMediaEnd();
    assert(strcmp(Received(server), "list-begin 频道\nlist-end\nend\n") == 0);

    GizletAppClose();
    close(server);
    close(listener);
    unlink(path);
    rmdir(dir);
    puts("gizlet_app_test: ok");
    return 0;
}
