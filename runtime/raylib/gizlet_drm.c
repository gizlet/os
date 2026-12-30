// Gizlet OS: what the app lifecycle client (gizlet_app.c) needs from raylib's
// DRM platform: releasing held input, and giving the display up for the
// background and taking it back; and taking EGL down in order as the window
// closes (ClosePlatform() calls it first). Both ES3 patches include this file at the end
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

// Waits up to half a second for the page flip in flight, whose handler gives
// the buffer it replaced back to the GBM surface
static void GizletDrmWaitFlip(void)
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
#endif
}

// Takes EGL down before ClosePlatform() frees the GBM device and surface its
// objects are made from. raylib frees those first, and the EGL surface and
// context only after it closes the DRM device, without ever releasing the
// context. With Mesa's glthread (Runtime 1 turns it on), the context's worker
// could still be running what rlglClose() had queued when gbm_device_destroy()
// freed Mesa's screen under it, and it jumped through a freed pointer: the
// program died of SIGBUS on its way out, every time the Launcher handed the
// screen over. Releasing the context finishes that work. The CRTC goes back to
// what it showed before this program while the surface is there, as
// ClosePlatform() would do later: destroying the surface removes the
// framebuffers of its buffers, and removing the one on screen would switch the
// display off. ClosePlatform() then finds nothing left of EGL to undo.
static void GizletDrmClose(void)
{
#if !defined(GRAPHICS_API_OPENGL_SOFTWARE)
    if (platform.device == EGL_NO_DISPLAY) return;
    eglMakeCurrent(platform.device, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
    GizletDrmWaitFlip();
    if (platform.crtc)
    {
        if (platform.connector)
        {
            drmModeSetCrtc(platform.fd, platform.crtc->crtc_id, platform.crtc->buffer_id,
                platform.crtc->x, platform.crtc->y, &platform.connector->connector_id, 1, &platform.crtc->mode);
            drmModeFreeConnector(platform.connector);
            platform.connector = NULL;
        }
        drmModeFreeCrtc(platform.crtc);
        platform.crtc = NULL;
    }
    // The front buffer goes back to its surface while the surface is there
    if (platform.prevBO)
    {
        gbm_surface_release_buffer(platform.gbmSurface, platform.prevBO);
        platform.prevBO = NULL;
    }
    if (platform.surface != EGL_NO_SURFACE) eglDestroySurface(platform.device, platform.surface);
    if (platform.context != EGL_NO_CONTEXT) eglDestroyContext(platform.device, platform.context);
    eglTerminate(platform.device);
    platform.surface = EGL_NO_SURFACE;
    platform.context = EGL_NO_CONTEXT;
    platform.device = EGL_NO_DISPLAY;
#endif
}

// Gives the display up for the background: the frame in flight finishes, then
// another program can become DRM master. The GBM and EGL surfaces stay, so the
// app keeps its textures and comes back with its last frame.
static bool GizletDrmSuspend(void)
{
#if defined(SUPPORT_DRM_CACHE) && !defined(GRAPHICS_API_OPENGL_SOFTWARE)
    GizletDrmWaitFlip();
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
