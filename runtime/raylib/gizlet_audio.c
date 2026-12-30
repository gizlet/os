// Gizlet OS: the music volume and audio output changes the app lifecycle
// client (gizlet_app.c) makes in raylib's audio. Both ES3 patches include this
// file in src/raudio.c after SetMasterVolume, where it sees raudio.c's AUDIO
// state and the gizletAppVolume and gizletMusicVolume statics they add before
// InitAudioDevice.

// Gizlet: the player's music volume for this app, from gizlet_app.c
__attribute__((visibility("hidden"))) void GizletAudioSetMusicVolume(float volume)
{
    gizletMusicVolume = volume;
    if (AUDIO.System.isReady) ma_device_set_master_volume(&AUDIO.System.device, gizletAppVolume*gizletMusicVolume);
}

// Gizlet: the audio output changed (Bluetooth, headphones, casting). Opens the
// default device again, so ALSA reads the new route; loaded sounds and music
// streams stay. False when no device opened: audio stays ready, sounds still
// load at the old rate, and gizlet_app.c tries again.
__attribute__((visibility("hidden"))) bool GizletAudioReopen(void)
{
    if (!AUDIO.System.isReady) return true;
    ma_uint32 sampleRate = AUDIO.System.device.sampleRate;
    ma_device_config config = ma_device_config_init(ma_device_type_playback);
    config.playback.pDeviceID = NULL;
    config.playback.format = AUDIO_DEVICE_FORMAT;
    config.playback.channels = AUDIO_DEVICE_CHANNELS;
    config.sampleRate = AUDIO_DEVICE_SAMPLE_RATE;
    config.periodSizeInFrames = AUDIO_DEVICE_PERIOD_SIZE_IN_FRAMES;
    config.dataCallback = OnSendAudioDataToDevice;
    config.pUserData = NULL;
    config.noPreSilencedOutputBuffer = true;
    config.noFixedSizedCallback = true;

    // Does nothing for a device a failed reopen left uninitialized.
    ma_device_uninit(&AUDIO.System.device);
    bool opened = (ma_device_init(&AUDIO.System.context, &config, &AUDIO.System.device) == MA_SUCCESS);
    if (opened && (ma_device_start(&AUDIO.System.device) != MA_SUCCESS))
    {
        ma_device_uninit(&AUDIO.System.device);
        opened = false;
    }
    if (!opened)
    {
        // A failed init leaves the device zeroed; sounds loaded meanwhile convert to this rate.
        AUDIO.System.device.sampleRate = sampleRate;
        TRACELOG(LOG_WARNING, "AUDIO: Gizlet: Failed to reopen the playback device, trying again");
        return false;
    }
    ma_device_set_master_volume(&AUDIO.System.device, gizletAppVolume*gizletMusicVolume);
    TRACELOG(LOG_INFO, "AUDIO: Gizlet: Playback device reopened for the new output");
    return true;
}
