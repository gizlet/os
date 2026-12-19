//! Without Unix sockets there is no system UI service: nothing plays in the
//! background and the dock has no Now Playing button.

use super::App;
use crate::input::Input;

pub struct NowPlayingUi;

impl NowPlayingUi {
    pub fn start() -> Self {
        NowPlayingUi
    }
}

impl App {
    pub fn now_playing_shown(&self) -> bool {
        false
    }

    pub fn now_playing_is_playing(&self) -> bool {
        false
    }

    pub fn now_playing_in_list(&self) -> bool {
        false
    }

    pub fn now_playing_volume(&self) -> f32 {
        1.0
    }

    pub fn adjust_now_playing_volume(&mut self, _delta: i32) {}

    pub fn switch_now_playing_source(&mut self, _delta: i32) {}

    /// Nothing ever plays: there is nothing to wait to hear.
    pub(super) fn now_playing_heard(&self) -> bool {
        true
    }

    pub(super) fn update_now_playing(&mut self, _input: &Input) {}

    pub(super) fn expect_return(&mut self, _launched: Option<String>) {}

    pub(super) fn open_now_playing(&mut self) {}

    pub(super) fn now_playing_input(&mut self, _input: &Input) {}

    pub(super) fn now_playing_place(&self) -> Option<(usize, usize, usize)> {
        None
    }

    pub(super) fn heavy_launch(&mut self, _id: &str) {}

    pub(super) fn stop_background(&mut self) {}

    pub(super) fn notify_rgb_leds(&mut self, _cfg: gizlet_launcher::rgb_leds::RgbLedConfig) {}

    pub(super) fn notify_audio_tuning(&mut self, _cfg: gizlet_launcher::audio_tuning::AudioTuning) {}
}
