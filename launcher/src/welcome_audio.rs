//! Procedural 44.1 kHz 16-bit PCM synthesizer and non-blocking playback worker
//! for the first-boot 3D language carousel and localized welcome animation.
//!
//! Zero external sound files are shipped: every tone is synthesized cleanly with
//! smooth attack/release ramps to prevent RK817 codec pops and played on a
//! dedicated background thread so ALSA open/close never stalls the 60 FPS loop.

use rayui::ffi;
use rayui::platform::sound;
use std::f32::consts::TAU;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub const SAMPLE_RATE: u32 = 44_100;
const IDLE_CLOSE_SECONDS: f64 = 1.8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WelcomeCue {
    /// Pentatonic glass-marimba pluck mapped to the focused language card index.
    Focus(usize),
    /// Soft downward wooden thock when bumping an unwrapped carousel boundary.
    Bump,
    /// Crisp ascending fourth spark when pressing A to confirm a language.
    ConfirmSpark,
    /// Warm Major-9th bell arpeggio + velvet fifth pad for the welcome animation.
    WelcomeChime,
}

const PENTATONIC: [f32; 6] = [523.25, 587.33, 659.25, 783.99, 880.00, 1046.50];

/// Mixes a single crystalline bell/marimba partial stack into `buf` starting at `start_sec`.
fn mix_bell(buf: &mut [f32], freq: f32, start_sec: f32, dur_sec: f32, peak: f32, shimmer: f32) {
    let sr = SAMPLE_RATE as f32;
    let start = (start_sec * sr).round() as usize;
    let count = (dur_sec * sr).round() as usize;
    let attack = (0.005 * sr).max(1.0);
    let release = (0.008 * sr).max(1.0);
    for i in 0..count {
        let idx = start + i;
        if idx >= buf.len() {
            break;
        }
        let t = i as f32 / sr;
        let frac = t / dur_sec.max(1e-4);
        let env = (i as f32 / attack).min(1.0)
            * (-4.6 * frac).exp()
            * (((count - i) as f32) / release).min(1.0);
        let p1 = TAU * freq * t;
        // 2nd harmonic triangle-like richness + fast-decaying 3rd harmonic sparkle.
        let h2_env = (-7.5 * frac).exp();
        let h3_env = (-15.0 * frac).exp();
        let sample = p1.sin()
            + shimmer * h2_env * (2.0 * p1).sin()
            + (shimmer * 0.35) * h3_env * (3.0 * p1).sin();
        buf[idx] += sample * env * peak;
    }
}

/// Mixes a gentle velvet sine pad undertone into `buf`.
fn mix_pad(buf: &mut [f32], freq: f32, dur_sec: f32, peak: f32) {
    let sr = SAMPLE_RATE as f32;
    let count = ((dur_sec * sr).round() as usize).min(buf.len());
    let attack = (0.14 * sr).max(1.0);
    let release = (0.04 * sr).max(1.0);
    for (i, slot) in buf.iter_mut().take(count).enumerate() {
        let t = i as f32 / sr;
        let frac = t / dur_sec.max(1e-4);
        let env = (i as f32 / attack).min(1.0)
            * (-2.6 * frac).exp()
            * (((count - i) as f32) / release).min(1.0);
        *slot += (TAU * freq * t).sin() * env * peak;
    }
}

/// Synthesizes `cue` into mono 16-bit PCM samples at [`SAMPLE_RATE`].
pub fn synthesize(cue: WelcomeCue) -> Vec<i16> {
    let dur_sec = match cue {
        WelcomeCue::Focus(_) => 0.20,
        WelcomeCue::Bump => 0.075,
        WelcomeCue::ConfirmSpark => 0.40,
        WelcomeCue::WelcomeChime => 1.56,
    };
    let n = (dur_sec * SAMPLE_RATE as f32).ceil() as usize;
    let mut buf = vec![0.0f32; n];

    match cue {
        WelcomeCue::Focus(index) => {
            let freq = PENTATONIC[index % PENTATONIC.len()];
            mix_bell(&mut buf, freq, 0.0, 0.19, 0.34, 0.34);
        }
        WelcomeCue::Bump => {
            let sr = SAMPLE_RATE as f32;
            let count = ((0.068 * sr) as usize).min(buf.len());
            let attack = (0.004 * sr).max(1.0);
            let release = (0.006 * sr).max(1.0);
            let mut phase = 0.0f32;
            for (i, slot) in buf.iter_mut().take(count).enumerate() {
                let frac = i as f32 / count.max(1) as f32;
                let freq = 215.0 * (125.0f32 / 215.0).powf(frac);
                phase += TAU * freq / sr;
                let env = (i as f32 / attack).min(1.0)
                    * (-5.5 * frac).exp()
                    * (((count - i) as f32) / release).min(1.0);
                *slot = phase.sin() * env * 0.32;
            }
        }
        WelcomeCue::ConfirmSpark => {
            mix_bell(&mut buf, 783.99, 0.0, 0.22, 0.28, 0.34);
            mix_bell(&mut buf, 1046.50, 0.045, 0.34, 0.34, 0.30);
        }
        WelcomeCue::WelcomeChime => {
            mix_pad(&mut buf, 261.63, 1.50, 0.18);
            mix_pad(&mut buf, 392.00, 1.50, 0.12);
            const NOTES: [f32; 5] = [523.25, 659.25, 783.99, 987.77, 1174.66];
            for (idx, &freq) in NOTES.iter().enumerate() {
                mix_bell(
                    &mut buf,
                    freq,
                    idx as f32 * 0.068,
                    0.96 - idx as f32 * 0.04,
                    0.29 - idx as f32 * 0.014,
                    0.26,
                );
            }
        }
    }

    // Soft tanh headroom limiter keeps peaks strictly below ±0.88 full-scale.
    buf.into_iter()
        .map(|s| ((s.tanh() * 0.88) * i16::MAX as f32).round() as i16)
        .collect()
}

enum Cmd {
    Play(WelcomeCue, f32),
    Stop,
}

/// Non-blocking audio player for the first-boot welcome flow.
/// Takes ownership of `rayui::platform::sound::Player` while active so only one
/// thread ever touches raylib's audio device at a time.
#[derive(Default)]
pub struct WelcomeAudio {
    tx: Option<Sender<Cmd>>,
    done: Option<Receiver<()>>,
    worker: Option<JoinHandle<()>>,
}

impl WelcomeAudio {
    /// Queues `cue` at `gain` (`0.0..=1.0`), starting the worker thread lazily.
    /// Returns `true` when `player` was taken/replaced to hand off the audio device.
    pub fn play(&mut self, player: &mut sound::Player, cue: WelcomeCue, gain: f32) -> bool {
        if gain <= 0.001 {
            return false;
        }
        if let Some(tx) = &self.tx {
            if tx.send(Cmd::Play(cue, gain)).is_ok() {
                return false;
            }
            self.join_finished();
        }
        let prev_player = std::mem::take(player);
        let (tx, rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let _ = tx.send(Cmd::Play(cue, gain));
        match std::thread::Builder::new().name("welcome-audio".into()).spawn(move || {
            run_worker(prev_player, rx);
            let _ = done_tx.send(());
        }) {
            Ok(worker) => {
                self.tx = Some(tx);
                self.done = Some(done_rx);
                self.worker = Some(worker);
                true
            }
            Err(_) => true,
        }
    }

    pub fn active(&self) -> bool {
        self.worker.is_some()
    }

    /// Polls whether the worker has finished playing and closed the audio device.
    pub fn tick(&mut self) {
        if let Some(done) = &self.done {
            if done.try_recv().is_ok() {
                self.join_finished();
            }
        }
    }

    /// Signals the worker to stop promptly and releases the audio device.
    pub fn stop(&mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(Cmd::Stop);
        }
        self.join_finished();
    }

    fn join_finished(&mut self) {
        self.tx = None;
        self.done = None;
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for WelcomeAudio {
    fn drop(&mut self) {
        self.stop();
    }
}

fn load_sound(samples: &mut [i16]) -> ffi::Sound {
    let wave = ffi::Wave {
        frameCount: samples.len() as u32,
        sampleRate: SAMPLE_RATE,
        sampleSize: 16,
        channels: 1,
        data: samples.as_mut_ptr().cast(),
    };
    unsafe { ffi::LoadSoundFromWave(wave) }
}

fn run_worker(prev_player: sound::Player, rx: Receiver<Cmd>) {
    drop(prev_player);
    let already_ready = unsafe { ffi::IsAudioDeviceReady() };
    if !already_ready {
        unsafe { ffi::InitAudioDevice() };
    }
    if !unsafe { ffi::IsAudioDeviceReady() } {
        return;
    }
    let owned_device = !already_ready;

    // Pre-synthesize every cue slot once on the worker thread for 0 ms trigger latency.
    let mut focus_sounds: Vec<ffi::Sound> = (0..PENTATONIC.len())
        .map(|i| load_sound(&mut synthesize(WelcomeCue::Focus(i))))
        .collect();
    let bump_sound = load_sound(&mut synthesize(WelcomeCue::Bump));
    let confirm_sound = load_sound(&mut synthesize(WelcomeCue::ConfirmSpark));
    let chime_sound = load_sound(&mut synthesize(WelcomeCue::WelcomeChime));

    let mut last_played = Instant::now();
    let mut stopping = false;

    loop {
        let wait = Duration::from_millis(25);
        match rx.recv_timeout(wait) {
            Ok(Cmd::Play(cue, gain)) => {
                let snd = match cue {
                    WelcomeCue::Focus(i) => focus_sounds[i % focus_sounds.len()],
                    WelcomeCue::Bump => bump_sound,
                    WelcomeCue::ConfirmSpark => confirm_sound,
                    WelcomeCue::WelcomeChime => chime_sound,
                };
                unsafe {
                    ffi::SetSoundVolume(snd, gain.clamp(0.0, 1.0));
                    ffi::PlaySound(snd);
                }
                last_played = Instant::now();
            }
            Ok(Cmd::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                stopping = true;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }

        let playing = unsafe {
            focus_sounds.iter().any(|&s| ffi::IsSoundPlaying(s))
                || ffi::IsSoundPlaying(bump_sound)
                || ffi::IsSoundPlaying(confirm_sound)
                || ffi::IsSoundPlaying(chime_sound)
        };
        if playing {
            last_played = Instant::now();
        }
        if stopping || (!playing && last_played.elapsed().as_secs_f64() >= IDLE_CLOSE_SECONDS) {
            break;
        }
    }

    unsafe {
        for snd in focus_sounds.drain(..) {
            ffi::StopSound(snd);
            ffi::UnloadSound(snd);
        }
        for snd in [bump_sound, confirm_sound, chime_sound] {
            ffi::StopSound(snd);
            ffi::UnloadSound(snd);
        }
        if owned_device {
            ffi::CloseAudioDevice();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_cues_synthesize_cleanly_without_clipping() {
        for cue in [
            WelcomeCue::Focus(0),
            WelcomeCue::Focus(3),
            WelcomeCue::Focus(9),
            WelcomeCue::Bump,
            WelcomeCue::ConfirmSpark,
            WelcomeCue::WelcomeChime,
        ] {
            let pcm = synthesize(cue);
            assert!(!pcm.is_empty(), "{cue:?}");
            let peak = pcm.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
            assert!(peak > 2000, "{cue:?} should be audible (peak {peak})");
            assert!(peak < i16::MAX as u16, "{cue:?} must not clip (peak {peak})");
            assert!(pcm[0].abs() < 200, "{cue:?} starts near zero");
            assert!(pcm[pcm.len() - 1].abs() < 200, "{cue:?} ends near zero");
        }
    }

    #[test]
    fn welcome_chime_has_expected_duration() {
        let pcm = synthesize(WelcomeCue::WelcomeChime);
        assert!(pcm.len() >= (SAMPLE_RATE as f32 * 1.5) as usize);
    }
}
