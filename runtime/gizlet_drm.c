// Gizlet OS: what the app lifecycle client (gizlet_app.c) needs from raylib's
// DRM platform: releasing held input, and giving the display up for the
// background and taking it back. Both ES3 patches include this file at the end
// of src/platforms/rcore_drm.c, right before gizlet_app.c, so it sees
// rcore_drm.c's CORE and platform state and its static helpers.

// Clears what raylib holds down, so nothing stays pressed while the FN menu has
// the controls or the app is in the background
static void GizletReleaseInput(void)
{
    memset(CORE.Input.Keyboard.currentKeyState, 0, sizeof(CORE.Input.Keyboard.currentKeyState));
    memset(CORE.Input.Keyboard.previousKeyState, 0, sizeof(CORE.Input.Keyboard.previousKeyState));
    CORE.Input.Keyboard.keyPressedQueueCount = 0;
    CORE.Input.Keyboard.charPressedQueueCount = 0;
    memset(CORE.Input.Gamepad.currentButtonState, 0, sizeof(CORE.Input.Gamepad.currentButtonState));
    memset(CORE.Input.Gamepad.previousButtonState, 0, sizeof(CORE.Input.Gamepad.previousButtonState));
    for (int i = 0; i < MAX_GAMEPADS; i++)
    {
        for (int j = 0; j < MAX_GAMEPAD_AXES; j++)
        {
            bool trigger = (j == GAMEPAD_AXIS_LEFT_TRIGGER) || (j == GAMEPAD_AXIS_RIGHT_TRIGGER);
            CORE.Input.Gamepad.axisState[i][j] = trigger? -1.0f : 0.0f;
        }
    }
    memset(CORE.Input.Mouse.currentButtonState, 0, sizeof(CORE.Input.Mouse.currentButtonState));
    memset(CORE.Input.Mouse.previousButtonState, 0, sizeof(CORE.Input.Mouse.previousButtonState));
    memset(platform.currentButtonStateEvdev, 0, sizeof(platform.currentButtonStateEvdev));
}

// Gives the display up for the background: the frame in flight finishes, then
// another program can become DRM master. The GBM and EGL surfaces stay, so the
// app keeps its textures and comes back with its last frame.
static bool GizletDrmSuspend(void)
{
#if defined(SUPPORT_DRM_CACHE) && !defined(GRAPHICS_API_OPENGL_SOFTWARE)
    drmEventContext evctx = {
        .version = DRM_EVENT_CONTEXT_VERSION,
        .page_flip_handler = PageFlipHandler
    };
    for (int i = 0; pendingFlip && (i < 25); i++)
    {
        struct pollfd pfd = { .fd = platform.fd, .events = POLLIN };
        if (poll(&pfd, 1, 20) > 0) drmHandleEvent(platform.fd, &evctx);
    }
    glFinish();
    if (drmDropMaster(platform.fd) != 0) TRACELOG(LOG_WARNING, "DISPLAY: DRM: Gizlet: Failed to drop DRM master: %s", strerror(errno));
    TRACELOG(LOG_INFO, "DISPLAY: DRM: Gizlet: Display given up for the background");
    return true;
#else
    return false;
#endif
}

// Takes the display back and shows the last frame again
static bool GizletDrmResume(void)
{
#if defined(SUPPORT_DRM_CACHE) && !defined(GRAPHICS_API_OPENGL_SOFTWARE)
    if (drmSetMaster(platform.fd) != 0) TRACELOG(LOG_WARNING, "DISPLAY: DRM: Gizlet: Failed to become DRM master: %s", strerror(errno));
    if (!platform.prevBO || !platform.crtc || !platform.connector) return false;
    uint32_t fbId = GetOrCreateFbForBo(platform.prevBO);
    if (!fbId || drmModeSetCrtc(platform.fd, platform.crtc->crtc_id, fbId, 0, 0, &platform.connector->connector_id, 1, &platform.connector->modes[platform.modeIndex]))
    {
        TRACELOG(LOG_WARNING, "DISPLAY: DRM: Gizlet: Failed to take the display back: %s", strerror(errno));
        return false;
    }
    crtcSet = true;
    TRACELOG(LOG_INFO, "DISPLAY: DRM: Gizlet: Display taken back");
    return true;
#else
    return false;
#endif
}
