/*
 * gizlet_app.h: Gizlet OS app lifecycle and media session, for apps built on
 * Gizlet Runtime 1's raylib (libraylib.so.600 and libraylib.so.620).
 *
 * raylib connects to Gizlet OS's system UI service (/run/gizlet/app.sock) in
 * InitWindow. Through it:
 *
 * - IsWindowFocused() is false while the FN system menu is open over the app.
 * - An app whose gizlet.toml declares `background = ["audio"]` can be sent to
 *   the background while its session plays. raylib then gives up the screen,
 *   IsWindowHidden() is true, EndDrawing() presents nothing and paces the loop
 *   at about 30 Hz, and input reads as released. Audio keeps playing; keep
 *   calling UpdateMusicStream(), and skip drawing while hidden to save power.
 *   When the player opens the app again, raylib takes the screen back and
 *   IsWindowHidden() is false.
 * - The music volume the player sets in the FN menu or on the Now Playing page
 *   multiplies raylib's master volume (SetMasterVolume still works on top).
 *
 * A media session tells the system what plays, so the FN menu, the Launcher's
 * Now Playing page and headphone buttons can show and control it. Calling
 * GizletMediaSetState() the first time starts it.
 *
 * These functions exist only in Gizlet Runtime 1's raylib. Code that also
 * builds against another raylib (desktop, web) should look them up with
 * dlsym(RTLD_DEFAULT, "GizletMediaSetState") and do without when missing.
 */
#ifndef GIZLET_APP_H
#define GIZLET_APP_H

#include <stdbool.h>

#if defined(__GNUC__)
#define GIZLET_APP_API __attribute__((visibility("default")))
#else
#define GIZLET_APP_API
#endif

#ifdef __cplusplus
extern "C" {
#endif

/* The commands an app accepts, for GizletMediaSetActions(). */
#define GIZLET_ACTION_PLAY     (1u << 0)
#define GIZLET_ACTION_PAUSE    (1u << 1)
#define GIZLET_ACTION_NEXT     (1u << 2)
#define GIZLET_ACTION_PREVIOUS (1u << 3)
#define GIZLET_ACTION_SEEK     (1u << 4)
#define GIZLET_ACTION_SKIPTO   (1u << 5)
#define GIZLET_ACTION_STOP     (1u << 6)

typedef enum {
    GIZLET_MEDIA_STOPPED = 0,
    GIZLET_MEDIA_PLAYING = 1,
    GIZLET_MEDIA_PAUSED = 2
} GizletMediaState;

typedef enum {
    GIZLET_CMD_NONE = 0,
    GIZLET_CMD_PLAY,
    GIZLET_CMD_PAUSE,
    GIZLET_CMD_NEXT,
    GIZLET_CMD_PREVIOUS,
    GIZLET_CMD_SEEK,
    GIZLET_CMD_SKIPTO,
    GIZLET_CMD_STOP
} GizletMediaCommandKind;

typedef struct {
    int command;    /* GizletMediaCommandKind */
    double seconds; /* GIZLET_CMD_SEEK: the absolute position */
    int index;      /* GIZLET_CMD_SKIPTO: the list item */
} GizletMediaCommand;

typedef struct {
    const char *title;   /* NULL or "" for none; at most 200 bytes are kept */
    const char *artist;
    const char *album;
    const char *artPath; /* absolute path of a PNG or JPEG cover, at most 2 MiB; NULL for none */
    double duration;     /* seconds; 0 for a live stream; below 0 when unknown */
} GizletMediaInfo;

typedef struct {
    const char *title;
    const char *subtitle; /* NULL for none */
} GizletMediaItem;

/* Which commands the session accepts (GIZLET_ACTION_*); none until set. */
GIZLET_APP_API void GizletMediaSetActions(unsigned int actions);
/* What plays now. */
GIZLET_APP_API void GizletMediaSetInfo(const GizletMediaInfo *info);
/* An optional list (channels, a queue) shown on the Now Playing page, at most
 * 200 items; HEADING names it ("频道"). COUNT 0 removes the list. */
GIZLET_APP_API void GizletMediaSetList(const char *heading, const GizletMediaItem *items, int count);
/* The list item that plays now, from 0; -1 for none. */
GIZLET_APP_API void GizletMediaSetCurrent(int index);
/* GizletMediaState, and the position in seconds (below 0 when unknown). */
GIZLET_APP_API void GizletMediaSetState(int state, double position);
/* Ends the session. */
GIZLET_APP_API void GizletMediaEnd(void);
/* Takes the oldest command waiting; false when there is none. */
GIZLET_APP_API bool GizletMediaPollCommand(GizletMediaCommand *command);
/* Whether another app or service plays now: a game can leave out its own music. */
GIZLET_APP_API bool GizletIsOtherAudioPlaying(void);
/* The music volume the player chose for this app, 0 to 1. raylib applies it
 * to its own audio already; apps that output sound another way multiply it in. */
GIZLET_APP_API float GizletGetMusicVolume(void);

#ifdef __cplusplus
}
#endif

#endif
