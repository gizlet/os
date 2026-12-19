//! Warm, handheld-speaker-friendly UI sound synthesizer and background audio player.
//!
//! Replaces `rayui::platform::sound::Player`'s bright 2–6.5 kHz FM bells and white-noise
//! ticks with soft, lower-midrange (`C4–C6`) marimba/droplet tones filtered smoothly above
//! ~2.2 kHz so interface feedback stays gentle and clear on tiny 1 W mono handheld speakers
//! as well as headphones.
//!
//! Preserves the exact non-blocking worker lifecycle, ALSA idle close, looping memory BGM
//! stream (`play_music` / `set_music_volume` / `stop_music`), synchronous `set_paused`
//! handoff for `AudioTest`, and `shutdown_fast` semantics.

use rayui::ffi;
use rayui::platform::sound::Sfx;
use std::borrow::Cow;
use std::f32::consts::{PI, TAU};
use std::ffi::CString;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub const RATE: u32 = 44_100;
pub const CHANNELS: u32 = 2;
const SR: f32 = RATE as f32;
const IDLE_SECONDS: f64 = 0.6;
const MUSIC_POLL_MS: u64 = 20;
const RETRY_SECONDS: f64 = 30.0;

mod note {
    pub const C4: f32 = 261.63;
    pub const G4: f32 = 392.00;
    pub const A4: f32 = 440.00;
    pub const C5: f32 = 523.25;
    pub const D5: f32 = 587.33;
    pub const E5: f32 = 659.25;
    pub const G5: f32 = 783.99;
    pub const A5: f32 = 880.00;
    pub const C6: f32 = 1046.50;
}

/// Renders `sfx` as interleaved 16-bit stereo PCM at [`RATE`], starting and ending cleanly at 0.
pub fn samples(sfx: Sfx) -> Vec<i16> {
    use note::*;
    match sfx {
        // Subtle warm wood-marimba tap for rapid D-pad navigation.
        Sfx::Move => {
            let mut m = Mix::new(0.11);
            m.marimba(0.0, E5 * 1.03, E5, 0.010, 0.020, 1.0, 0.0, 0.14);
            m.warm_space(0.08);
            m.finish(-19.0)
        }
        // Friendly rising fourth, left to right.
        Sfx::Confirm => {
            let mut m = Mix::new(0.34);
            m.marimba(0.0, G4 * 0.98, G4, 0.012, 0.042, 0.85, -0.18, 0.16);
            m.marimba(0.046, C5 * 0.98, C5, 0.012, 0.078, 1.0, 0.18, 0.14);
            m.warm_space(0.12);
            m.finish(-15.0)
        }
        // Soft falling third, right to left.
        Sfx::Back => {
            let mut m = Mix::new(0.28);
            m.droplet(0.0, E5, E5 * 0.98, 0.015, 0.036, 0.78, 0.16);
            m.droplet(0.042, C5 * 1.04, C5, 0.024, 0.062, 1.0, -0.16);
            m.warm_space(0.10);
            m.finish(-16.0)
        }
        // Clean round middle bubble to gauge hardware volume without ear fatigue.
        Sfx::Volume => {
            let mut m = Mix::new(0.24);
            m.droplet(0.0, A4 * 0.94, A4, 0.016, 0.058, 1.0, 0.0);
            m.warm_space(0.08);
            m.finish(-10.0)
        }
        // Smooth rising fifth droplet for opening a panel or page.
        Sfx::Open => {
            let mut m = Mix::new(0.32);
            m.droplet(0.0, C5, G5, 0.056, 0.072, 1.0, -0.10);
            m.marimba(0.052, G5, G5, 0.008, 0.068, 0.42, 0.15, 0.10);
            m.warm_space(0.13);
            m.finish(-15.0)
        }
        // Smooth falling fifth droplet for closing a panel or page.
        Sfx::Close => {
            let mut m = Mix::new(0.26);
            m.droplet(0.0, G5, C5, 0.052, 0.062, 1.0, 0.10);
            m.warm_space(0.10);
            m.finish(-16.0)
        }
        // Warm rising pair for enabling a switch.
        Sfx::On => {
            let mut m = Mix::new(0.28);
            m.marimba(0.0, E5, E5, 0.008, 0.032, 0.78, -0.14, 0.14);
            m.marimba(0.042, A5 * 0.98, A5, 0.010, 0.064, 1.0, 0.14, 0.12);
            m.warm_space(0.11);
            m.finish(-15.0)
        }
        // Gentle falling pair for disabling a switch.
        Sfx::Off => {
            let mut m = Mix::new(0.25);
            m.droplet(0.0, A5, A5 * 0.98, 0.012, 0.028, 0.72, 0.14);
            m.droplet(0.042, E5 * 1.03, E5, 0.018, 0.052, 1.0, -0.14);
            m.warm_space(0.09);
            m.finish(-17.0)
        }
        // Muted low wooden thock at a list or grid boundary.
        Sfx::Edge => {
            let mut m = Mix::new(0.16);
            m.droplet(0.0, 195.0, 125.0, 0.034, 0.036, 1.0, 0.0);
            m.warm_space(0.05);
            m.finish(-16.0)
        }
        // Light crisp page-turn pair for L/R/L2/R2 section switches.
        Sfx::Tab => {
            let mut m = Mix::new(0.20);
            m.marimba(0.0, D5, D5, 0.006, 0.024, 0.72, -0.18, 0.12);
            m.marimba(0.030, G5, G5, 0.008, 0.040, 1.0, 0.18, 0.12);
            m.warm_space(0.10);
            m.finish(-16.0)
        }
        // Warm ascending C-major marimba arpeggio over a soft velvet undertone.
        Sfx::Launch => {
            let mut m = Mix::new(0.68);
            m.pad(0.0, C4, 0.54, 0.28);
            for (i, (f, pan)) in [(C5, -0.32), (E5, -0.10), (G5, 0.12), (C6, 0.32)].into_iter().enumerate() {
                let tau = if i == 3 { 0.15 } else { 0.062 };
                let gain = if i == 3 { 1.0 } else { 0.82 };
                m.marimba(0.048 * i as f32, f * 0.99, f, 0.010, tau, gain, pan, 0.14);
            }
            m.warm_space(0.16);
            m.finish(-13.0)
        }
    }
}

struct Mix {
    l: Vec<f32>,
    r: Vec<f32>,
}

fn place(pan: f32) -> (f32, f32) {
    let a = (pan.clamp(-1.0, 1.0) + 1.0) * PI / 4.0;
    (a.cos(), a.sin())
}

fn decay(tau: f32) -> f32 {
    (-1.0 / (tau.max(1e-4) * SR)).exp()
}

fn wrap(phase: f32) -> f32 {
    if phase >= TAU {
        phase - TAU
    } else {
        phase
    }
}

fn smooth_rise(t: f32, rise: f32) -> f32 {
    if t >= rise || rise <= 0.0 {
        1.0
    } else {
        0.5 - 0.5 * (PI * (t / rise).clamp(0.0, 1.0)).cos()
    }
}

impl Mix {
    fn new(seconds: f32) -> Self {
        let n = (seconds * SR).ceil() as usize;
        Self { l: vec![0.0; n], r: vec![0.0; n] }
    }

    fn add(&mut self, at: f32, len: f32, pan: f32, mut voice: impl FnMut(f32) -> f32) {
        let start = (at * SR) as usize;
        let n = ((len * SR) as usize).min(self.l.len().saturating_sub(start));
        let (gl, gr) = place(pan);
        for i in 0..n {
            let v = voice(i as f32 / SR);
            self.l[start + i] += v * gl;
            self.r[start + i] += v * gr;
        }
    }

    /// Soft marimba tone: pure fundamental + gentle quickly-decaying 2nd harmonic
    /// with a 4 ms raised-cosine attack (zero click, zero metallic FM).
    #[allow(clippy::too_many_arguments)]
    fn marimba(&mut self, at: f32, f0: f32, f1: f32, glide: f32, tau: f32, gain: f32, pan: f32, h2: f32) {
        let step = (f1 / f0).powf(1.0 / (glide.max(1e-3) * SR));
        let (k1, k2) = (decay(tau), decay(tau * 0.42));
        let (mut f, mut e1, mut e2, mut phase) = (f0, gain, gain * h2, 0.0f32);
        self.add(at, glide + tau * 6.5, pan, move |t| {
            f = if t < glide { f * step } else { f1 };
            phase = wrap(phase + TAU * f / SR);
            let v = phase.sin() * e1 + (2.0 * phase).sin() * e2;
            e1 *= k1;
            e2 *= k2;
            v * smooth_rise(t, 0.004)
        });
    }

    /// Smooth sine droplet gliding from `f0` to `f1` with a tiny warm octave touch.
    #[allow(clippy::too_many_arguments)]
    fn droplet(&mut self, at: f32, f0: f32, f1: f32, glide: f32, tau: f32, gain: f32, pan: f32) {
        let step = (f1 / f0).powf(1.0 / (glide.max(1e-3) * SR));
        let k = decay(tau);
        let (mut f, mut env, mut phase) = (f0, gain, 0.0f32);
        self.add(at, glide + tau * 6.5, pan, move |t| {
            f = if t < glide { f * step } else { f1 };
            phase = wrap(phase + TAU * f / SR);
            let v = (phase.sin() + 0.07 * (2.0 * phase).sin()) * env;
            env *= k;
            v * smooth_rise(t, 0.0045)
        });
    }

    /// Soft velvet undertone pad for `Launch`.
    fn pad(&mut self, at: f32, f: f32, dur: f32, gain: f32) {
        let k = decay(dur * 0.42);
        let (mut env, mut phase) = (gain, 0.0f32);
        self.add(at, dur, 0.0, move |t| {
            phase = wrap(phase + TAU * f / SR);
            let v = phase.sin() * env * smooth_rise(t, 0.032);
            env *= k;
            v
        });
    }

    /// Gentle damped early reflection (no comb ringing) to keep stereo tones natural.
    fn warm_space(&mut self, wet: f32) {
        let n = self.l.len();
        if n == 0 || wet <= 0.0 {
            return;
        }
        let a = 1.0 - (-TAU * 1800.0 / SR).exp();
        let mut lp = 0.0f32;
        let mono: Vec<f32> = (0..n)
            .map(|i| {
                lp += a * ((self.l[i] + self.r[i]) * 0.5 - lp);
                lp
            })
            .collect();
        let dl = (0.011 * SR) as usize;
        let dr = (0.0145 * SR) as usize;
        for i in dl..n {
            self.l[i] += mono[i - dl] * wet;
        }
        for i in dr..n {
            self.r[i] += mono[i - dr] * wet;
        }
    }

    /// Applies a smooth 2-pass ~2.2 kHz low-pass filter, cosine edge fades, and
    /// normalizes peak level to `target_db` dBFS.
    fn finish(mut self, target_db: f32) -> Vec<i16> {
        let n = self.l.len();
        let alpha = 1.0 - (-TAU * 2200.0 / SR).exp();
        for ch in [&mut self.l, &mut self.r] {
            for _ in 0..2 {
                let mut y = 0.0f32;
                for s in ch.iter_mut() {
                    y += alpha * (*s - y);
                    *s = y;
                }
            }
        }
        let fade_in = ((0.0025 * SR) as usize).min(n / 4);
        let fade_out = ((0.014 * SR) as usize).min(n / 2);
        for i in 0..fade_in {
            let g = 0.5 - 0.5 * (PI * i as f32 / fade_in.max(1) as f32).cos();
            self.l[i] *= g;
            self.r[i] *= g;
        }
        for i in 0..fade_out {
            let idx = n - 1 - i;
            let g = 0.5 - 0.5 * (PI * i as f32 / fade_out.max(1) as f32).cos();
            self.l[idx] *= g;
            self.r[idx] *= g;
        }
        let peak = self
            .l
            .iter()
            .chain(self.r.iter())
            .fold(0.0f32, |m, &s| m.max(s.abs()));
        let scale = if peak > 1e-6 {
            10.0f32.powf(target_db / 20.0) / peak
        } else {
            0.0
        };
        let mut out = Vec::with_capacity(n * 2);
        for i in 0..n {
            let sl = (self.l[i] * scale).clamp(-0.98, 0.98);
            let sr = (self.r[i] * scale).clamp(-0.98, 0.98);
            out.push((sl * i16::MAX as f32).round() as i16);
            out.push((sr * i16::MAX as f32).round() as i16);
        }
        out
    }
}

fn seconds(samples: &[i16]) -> f64 {
    samples.len() as f64 / f64::from(CHANNELS) / f64::from(RATE)
}

fn clamp_gain(gain: f32) -> f32 {
    if gain.is_finite() { gain.clamp(0.0, 1.0) } else { 0.0 }
}

fn normalize_file_type(file_type: &str) -> Option<CString> {
    if file_type.is_empty() || file_type == "." || file_type.bytes().any(|b| b == 0) {
        return None;
    }
    if file_type.starts_with('.') {
        CString::new(file_type).ok()
    } else {
        CString::new(format!(".{file_type}")).ok()
    }
}

enum MusicBytes {
    Static(&'static [u8]),
    Owned(Arc<[u8]>),
}

impl From<Cow<'static, [u8]>> for MusicBytes {
    fn from(data: Cow<'static, [u8]>) -> Self {
        match data {
            Cow::Borrowed(s) => Self::Static(s),
            Cow::Owned(v) => Self::Owned(Arc::from(v)),
        }
    }
}

impl MusicBytes {
    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Static(s) => s,
            Self::Owned(a) => a,
        }
    }
}

struct ActiveMusic<M> {
    handle: M,
    data: MusicBytes,
}

enum AudioCmd {
    Play(Sfx, f32, f32),
    PlayMusic {
        file_type: CString,
        data: MusicBytes,
        gain: f32,
    },
    SetMusicVolume(f32),
    StopMusic,
    Release(Sender<()>),
    Shutdown,
}

trait AudioBackend: Send + 'static {
    type Sound: Copy;
    type Music: Copy;
    fn is_device_ready(&mut self) -> bool;
    fn init_device(&mut self);
    fn close_device(&mut self);
    fn load_sound(&mut self, data: &[i16]) -> Self::Sound;
    fn unload_sound(&mut self, sound: Self::Sound);
    fn play_sound(&mut self, sound: Self::Sound, gain: f32, pan: f32);
    fn load_music(&mut self, file_type: &std::ffi::CStr, data: &[u8], gain: f32) -> Option<Self::Music>;
    fn set_music_volume(&mut self, music: Self::Music, gain: f32);
    fn update_music(&mut self, music: Self::Music);
    fn unload_music(&mut self, music: Self::Music);
}

struct RaylibAudio;

impl AudioBackend for RaylibAudio {
    type Sound = ffi::Sound;
    type Music = ffi::Music;

    fn is_device_ready(&mut self) -> bool {
        unsafe { ffi::IsAudioDeviceReady() }
    }

    fn init_device(&mut self) {
        unsafe { ffi::InitAudioDevice() };
    }

    fn close_device(&mut self) {
        unsafe { ffi::CloseAudioDevice() };
    }

    fn load_sound(&mut self, data: &[i16]) -> ffi::Sound {
        let wave = ffi::Wave {
            frameCount: (data.len() / CHANNELS as usize) as u32,
            sampleRate: RATE,
            sampleSize: 16,
            channels: CHANNELS,
            data: data.as_ptr() as *mut std::ffi::c_void,
        };
        unsafe { ffi::LoadSoundFromWave(wave) }
    }

    fn unload_sound(&mut self, sound: ffi::Sound) {
        unsafe {
            ffi::StopSound(sound);
            ffi::UnloadSound(sound);
        }
    }

    fn play_sound(&mut self, sound: ffi::Sound, gain: f32, pan: f32) {
        // Gentle stereo pan so mono handheld speakers sum cleanly without volume dips.
        let gentle_pan = (pan.clamp(-1.0, 1.0) * 0.55).clamp(-1.0, 1.0);
        unsafe {
            ffi::SetSoundVolume(sound, clamp_gain(gain));
            ffi::SetSoundPan(sound, gentle_pan);
            ffi::PlaySound(sound);
        }
    }

    fn load_music(&mut self, file_type: &std::ffi::CStr, data: &[u8], gain: f32) -> Option<ffi::Music> {
        let len = i32::try_from(data.len()).ok().filter(|&n| n > 0)?;
        unsafe {
            let mut music = ffi::LoadMusicStreamFromMemory(file_type.as_ptr(), data.as_ptr(), len);
            if !ffi::IsMusicValid(music) {
                return None;
            }
            music.looping = true;
            ffi::SetMusicVolume(music, clamp_gain(gain));
            ffi::PlayMusicStream(music);
            ffi::UpdateMusicStream(music);
            Some(music)
        }
    }

    fn set_music_volume(&mut self, music: ffi::Music, gain: f32) {
        unsafe { ffi::SetMusicVolume(music, clamp_gain(gain)) };
    }

    fn update_music(&mut self, music: ffi::Music) {
        unsafe { ffi::UpdateMusicStream(music) };
    }

    fn unload_music(&mut self, music: ffi::Music) {
        unsafe { ffi::UnloadMusicStream(music) };
    }
}

struct AudioWorker {
    tx: Sender<AudioCmd>,
    abort_init: Arc<AtomicBool>,
    audio_open: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl AudioWorker {
    fn spawn() -> Option<Self> {
        Self::spawn_with(RaylibAudio)
    }

    fn spawn_with<B: AudioBackend>(backend: B) -> Option<Self> {
        let (tx, rx) = mpsc::channel();
        let abort_init = Arc::new(AtomicBool::new(false));
        let audio_open = Arc::new(AtomicBool::new(false));
        let a = Arc::clone(&abort_init);
        let o = Arc::clone(&audio_open);
        let handle = std::thread::Builder::new()
            .name("launcher-audio".into())
            .spawn(move || audio_thread(rx, a, o, backend))
            .ok()?;
        Some(Self { tx, abort_init, audio_open, handle: Some(handle) })
    }
}

fn audio_thread<B: AudioBackend>(
    rx: Receiver<AudioCmd>,
    abort_init: Arc<AtomicBool>,
    audio_open: Arc<AtomicBool>,
    mut backend: B,
) {
    let mut sounds: Vec<B::Sound> = Vec::new();
    let mut music: Option<ActiveMusic<B::Music>> = None;
    let mut owned_device = false;
    let mut retry_at: Option<Instant> = None;
    let cached: Vec<Vec<i16>> = Sfx::ALL.into_iter().map(samples).collect();
    let lengths: Vec<Duration> = cached.iter().map(|s| Duration::from_secs_f64(seconds(s))).collect();
    let mut quiet_at = Instant::now();
    let mut last_music_update = Instant::now();
    let idle = Duration::from_secs_f64(IDLE_SECONDS);
    let music_poll = Duration::from_millis(MUSIC_POLL_MS);
    let retry = Duration::from_secs_f64(RETRY_SECONDS);

    let stop_active = |backend: &mut B, active: ActiveMusic<B::Music>| {
        backend.unload_music(active.handle);
        drop(active.data);
    };

    let close =
        |backend: &mut B, sounds: &mut Vec<B::Sound>, music: &mut Option<ActiveMusic<B::Music>>, owned: &mut bool| {
            if let Some(active) = music.take() {
                stop_active(backend, active);
            }
            if sounds.is_empty() && !*owned {
                return;
            }
            for sound in sounds.drain(..) {
                backend.unload_sound(sound);
            }
            if *owned {
                backend.close_device();
            }
            *owned = false;
            audio_open.store(false, Ordering::Release);
        };

    enum Open {
        Ready,
        Unavailable,
        Abort,
    }

    let ensure_open = |backend: &mut B,
                       sounds: &mut Vec<B::Sound>,
                       music: &mut Option<ActiveMusic<B::Music>>,
                       owned: &mut bool,
                       retry_at: &mut Option<Instant>|
     -> Open {
        if !sounds.is_empty() {
            return Open::Ready;
        }
        if retry_at.is_some_and(|at| Instant::now() < at) {
            return Open::Unavailable;
        }
        let already_ready = backend.is_device_ready();
        if !already_ready {
            if abort_init.load(Ordering::Acquire) {
                return Open::Abort;
            }
            backend.init_device();
        }
        if !backend.is_device_ready() {
            *retry_at = Some(Instant::now() + retry);
            return Open::Unavailable;
        }
        *owned = !already_ready;
        if abort_init.load(Ordering::Acquire) {
            close(backend, sounds, music, owned);
            return Open::Abort;
        }
        *retry_at = None;
        for data in &cached {
            sounds.push(backend.load_sound(data));
        }
        audio_open.store(true, Ordering::Release);
        Open::Ready
    };

    loop {
        if abort_init.load(Ordering::Acquire) {
            break;
        }
        let cmd = if let Some(ref active) = music {
            let wait = music_poll.saturating_sub(last_music_update.elapsed());
            match rx.recv_timeout(wait) {
                Ok(cmd) => cmd,
                Err(RecvTimeoutError::Timeout) => {
                    backend.update_music(active.handle);
                    last_music_update = Instant::now();
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        } else if !sounds.is_empty() || owned_device {
            match rx.recv_timeout(quiet_at.saturating_duration_since(Instant::now()) + idle) {
                Ok(cmd) => cmd,
                Err(RecvTimeoutError::Timeout) => {
                    close(&mut backend, &mut sounds, &mut music, &mut owned_device);
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match rx.recv() {
                Ok(cmd) => cmd,
                Err(_) => break,
            }
        };
        match cmd {
            AudioCmd::Shutdown => break,
            AudioCmd::Release(ack_tx) => {
                close(&mut backend, &mut sounds, &mut music, &mut owned_device);
                retry_at = None;
                let _ = ack_tx.send(());
            }
            AudioCmd::Play(sfx, gain, pan) => {
                if abort_init.load(Ordering::Acquire) {
                    break;
                }
                match ensure_open(&mut backend, &mut sounds, &mut music, &mut owned_device, &mut retry_at) {
                    Open::Ready => {}
                    Open::Unavailable => continue,
                    Open::Abort => break,
                }
                let i = sfx as usize;
                backend.play_sound(sounds[i], gain, pan);
                quiet_at = quiet_at.max(Instant::now() + lengths[i]);
            }
            AudioCmd::PlayMusic { file_type, data, gain } => {
                if abort_init.load(Ordering::Acquire) {
                    break;
                }
                match ensure_open(&mut backend, &mut sounds, &mut music, &mut owned_device, &mut retry_at) {
                    Open::Ready => {}
                    Open::Unavailable => continue,
                    Open::Abort => break,
                }
                if let Some(old) = music.take() {
                    stop_active(&mut backend, old);
                }
                if let Some(handle) = backend.load_music(&file_type, data.as_slice(), gain) {
                    music = Some(ActiveMusic { handle, data });
                    last_music_update = Instant::now();
                } else {
                    quiet_at = quiet_at.max(Instant::now());
                }
            }
            AudioCmd::SetMusicVolume(gain) => {
                if let Some(ref active) = music {
                    backend.set_music_volume(active.handle, gain);
                }
            }
            AudioCmd::StopMusic => {
                if let Some(old) = music.take() {
                    stop_active(&mut backend, old);
                    quiet_at = quiet_at.max(Instant::now());
                }
            }
        }
        if let Some(ref active) = music {
            if last_music_update.elapsed() >= music_poll {
                backend.update_music(active.handle);
                last_music_update = Instant::now();
            }
        }
    }
    close(&mut backend, &mut sounds, &mut music, &mut owned_device);
}

#[derive(Default)]
pub struct Player {
    worker: Option<AudioWorker>,
    paused: bool,
    shut_down: bool,
}

impl Player {
    #[allow(dead_code)]
    pub fn play(&mut self, sfx: Sfx, gain: f32, now: f64) {
        self.play_at(sfx, gain, 0.0, now);
    }

    pub fn play_at(&mut self, sfx: Sfx, gain: f32, pan: f32, _now: f64) {
        if self.shut_down || self.paused {
            return;
        }
        if self.worker.is_none() {
            self.worker = AudioWorker::spawn();
        }
        if let Some(w) = &self.worker {
            let _ = w.tx.send(AudioCmd::Play(sfx, gain, pan));
        }
    }

    pub fn play_music(&mut self, file_type: &str, data: impl Into<Cow<'static, [u8]>>, gain: f32, _now: f64) {
        if self.shut_down || self.paused {
            return;
        }
        let Some(file_type) = normalize_file_type(file_type) else {
            return;
        };
        let data = data.into();
        if data.is_empty() || i32::try_from(data.len()).is_err() {
            return;
        }
        if self.worker.is_none() {
            self.worker = AudioWorker::spawn();
        }
        if let Some(w) = &self.worker {
            let _ = w.tx.send(AudioCmd::PlayMusic { file_type, data: data.into(), gain: clamp_gain(gain) });
        }
    }

    pub fn set_music_volume(&mut self, gain: f32) {
        if self.shut_down || self.paused {
            return;
        }
        if let Some(w) = &self.worker {
            let _ = w.tx.send(AudioCmd::SetMusicVolume(clamp_gain(gain)));
        }
    }

    pub fn stop_music(&mut self) {
        if self.shut_down {
            return;
        }
        if let Some(w) = &self.worker {
            let _ = w.tx.send(AudioCmd::StopMusic);
        }
    }

    pub fn tick(&mut self, _now: f64) {}

    pub fn set_paused(&mut self, paused: bool) {
        if self.shut_down || self.paused == paused {
            return;
        }
        self.paused = paused;
        if paused {
            if let Some(w) = &self.worker {
                let (ack_tx, ack_rx) = mpsc::channel();
                if w.tx.send(AudioCmd::Release(ack_tx)).is_ok() {
                    let _ = ack_rx.recv_timeout(Duration::from_secs(2));
                }
            }
        }
    }

    pub fn shutdown_fast(&mut self) {
        self.shut_down = true;
        if let Some(mut w) = self.worker.take() {
            w.abort_init.store(true, Ordering::Release);
            let _ = w.tx.send(AudioCmd::Shutdown);
            if w.audio_open.load(Ordering::Acquire) {
                if let Some(handle) = w.handle.take() {
                    let _ = handle.join();
                }
            }
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        if let Some(mut w) = self.worker.take() {
            w.abort_init.store(true, Ordering::Release);
            let _ = w.tx.send(AudioCmd::Shutdown);
            if let Some(handle) = w.handle.take() {
                let _ = handle.join();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn all_sfx_are_warm_click_free_and_restrained() {
        for sfx in Sfx::ALL {
            let pcm = samples(sfx);
            assert!(!pcm.is_empty(), "{sfx:?} must not be empty");
            assert_eq!(pcm.len() % 2, 0, "{sfx:?} must be interleaved stereo");
            // Starts and ends at silence (zero codec pop).
            assert_eq!(pcm[0], 0, "{sfx:?} left start");
            assert_eq!(pcm[1], 0, "{sfx:?} right start");
            assert_eq!(pcm[pcm.len() - 2], 0, "{sfx:?} left end");
            assert_eq!(pcm[pcm.len() - 1], 0, "{sfx:?} right end");

            let peak = pcm.iter().map(|&s| i32::from(s).abs()).max().unwrap_or(0) as f32 / i16::MAX as f32;
            let peak_db = 20.0 * peak.max(1e-6).log10();
            let max_allowed_db = match sfx {
                Sfx::Volume => -9.5,
                Sfx::Launch => -12.5,
                Sfx::Move => -18.0,
                _ => -14.5,
            };
            assert!(
                peak_db <= max_allowed_db,
                "{sfx:?} peak {peak_db:.2} dBFS exceeds gentle cap {max_allowed_db:.1} dBFS"
            );
            assert!(peak_db >= -22.0, "{sfx:?} peak {peak_db:.2} dBFS is too quiet");

            // Check high-frequency harshness via 1st-difference energy ratio on mono sum.
            // For a pure sine at f Hz, diff/total energy ratio ≈ (2 * sin(pi * f / SR))^2:
            // at 1 kHz ≈ 0.02, at 2 kHz ≈ 0.08, at 5 kHz ≈ 0.49. Keeping < 0.05 guarantees
            // warm low-midrange energy with zero shrill 3–8 kHz hiss/metal.
            let mono: Vec<f32> = pcm
                .chunks_exact(2)
                .map(|lr| (f32::from(lr[0]) + f32::from(lr[1])) * 0.5 / i16::MAX as f32)
                .collect();
            let total_e: f32 = mono.iter().map(|s| s * s).sum();
            let diff_e: f32 = mono.windows(2).map(|w| (w[1] - w[0]).powi(2)).sum();
            let hf_ratio = diff_e / total_e.max(1e-9);
            assert!(
                hf_ratio < 0.05,
                "{sfx:?} has excessive high-frequency energy ratio ({hf_ratio:.4})"
            );
        }
    }

    #[derive(Clone, Default)]
    struct MockLog(Arc<Mutex<Vec<&'static str>>>);

    struct MockBackend {
        ready: bool,
        log: MockLog,
    }

    impl AudioBackend for MockBackend {
        type Sound = usize;
        type Music = usize;
        fn is_device_ready(&mut self) -> bool { self.ready }
        fn init_device(&mut self) {
            self.ready = true;
            self.log.0.lock().unwrap().push("init");
        }
        fn close_device(&mut self) {
            self.ready = false;
            self.log.0.lock().unwrap().push("close");
        }
        fn load_sound(&mut self, _data: &[i16]) -> usize { 1 }
        fn unload_sound(&mut self, _sound: usize) {}
        fn play_sound(&mut self, _sound: usize, _gain: f32, _pan: f32) {
            self.log.0.lock().unwrap().push("play");
        }
        fn load_music(&mut self, _ft: &std::ffi::CStr, _data: &[u8], _gain: f32) -> Option<usize> {
            self.log.0.lock().unwrap().push("load_music");
            Some(1)
        }
        fn set_music_volume(&mut self, _m: usize, _gain: f32) {}
        fn update_music(&mut self, _m: usize) {}
        fn unload_music(&mut self, _m: usize) {
            self.log.0.lock().unwrap().push("unload_music");
        }
    }

    #[test]
    fn pause_synchronously_releases_audio_device() {
        let log = MockLog::default();
        let mut player = Player {
            worker: AudioWorker::spawn_with(MockBackend { ready: false, log: log.clone() }),
            paused: false,
            shut_down: false,
        };
        player.play_at(Sfx::Move, 1.0, 0.0, 0.0);
        player.set_paused(true);
        let events = log.0.lock().unwrap().clone();
        assert!(events.contains(&"init"));
        assert!(events.contains(&"play"));
        assert_eq!(events.last(), Some(&"close"));
        player.set_paused(false);
        player.shutdown_fast();
    }
}
