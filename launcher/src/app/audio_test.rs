//! Interactive state and non-blocking ALSA/RK817 worker for `Page::AudioTest`.

use super::{App, Page};
use crate::i18n::T;
use crate::input::{Action, Input};
use gizlet_launcher::diagnostics::audio::{
    write_snapshot_report, AlsaCard, AlsaDevice, AudioBaseline, AudioDiagSession,
    AudioHardwareReport, AudioPaths, MixerState, MixerVolume, PcmSubstreamInfo, PlaybackMux,
    PopReproConfig, Rk817Regmap, SampleRate, SynthOptions, TestPattern,
};
use gizlet_launcher::diagnostics::{format_utc_timestamp, BoardModel, DebugGpioPin, GpioDirection};
use rayui::platform::sound::Player;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

/// Selectable `GPIO3_PA7` external speaker amp override mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Gpio3Pa7Override {
    #[default]
    Default,
    ForceLo,
    ForceHi,
}

impl Gpio3Pa7Override {
    pub const ALL: &'static [Self] = &[Self::Default, Self::ForceLo, Self::ForceHi];

    pub fn step(self, delta: isize) -> Self {
        let len = Self::ALL.len() as isize;
        let idx = Self::ALL.iter().position(|&v| v == self).unwrap_or(0) as isize;
        Self::ALL[(idx + delta).rem_euclid(len) as usize]
    }

    pub fn label(self) -> T {
        match self {
            Self::Default => T::AudioTestGpioDefault,
            Self::ForceLo => T::AudioTestGpioForceLo,
            Self::ForceHi => T::AudioTestGpioForceHi,
        }
    }
}

/// Interactive control rows on `Page::AudioTest`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioTestRow {
    PlayStop,
    Route,
    Gpio3Pa7,
    Master,
    Pattern,
    SampleRate,
    AlsaDevice,
    Prewarm,
    PmdownTime,
    JackService,
    RegmapView,
}

impl AudioTestRow {
    pub const ALL: &'static [Self] = &[
        Self::PlayStop,
        Self::Route,
        Self::Gpio3Pa7,
        Self::Master,
        Self::Pattern,
        Self::SampleRate,
        Self::AlsaDevice,
        Self::Prewarm,
        Self::PmdownTime,
        Self::JackService,
        Self::RegmapView,
    ];
}

enum WorkerCmd {
    SetMux(PlaybackMux),
    SetInternalSpeakers(bool),
    SetGpio3Pa7(Gpio3Pa7Override),
    SetMaster(u8),
    SetPmdown(i32),
    SetJackPaused(bool),
    Play {
        epoch: u64,
        pattern: TestPattern,
        device: AlsaDevice,
        synth: SynthOptions,
    },
    Stop {
        epoch: u64,
    },
    ResetBaseline,
    SaveSnapshot,
    Shutdown,
}

struct WorkerUpdate {
    report: AudioHardwareReport,
    baseline: AudioBaseline,
    playing: bool,
    play_epoch: u64,
    gpio_override: Gpio3Pa7Override,
    jack_paused: bool,
}

enum WorkerEvent {
    Update(Box<WorkerUpdate>),
    PlaybackFinished(u64),
    Error(String),
    SnapshotSaved(PathBuf),
    BaselineRestored,
}

/// Interactive audio hardware diagnostic state (`Page::AudioTest`).
pub struct AudioTestState {
    pub focus: usize,
    pub pattern: TestPattern,
    pub sample_rate: SampleRate,
    pub alsa_device: AlsaDevice,
    pub prewarm_ms: u32,
    pub master_vol: u8,
    pub pmdown_ms: i32,
    pub gpio_override: Gpio3Pa7Override,
    pub jack_paused: bool,
    pub playing: bool,
    play_epoch: u64,
    pub loading: bool,
    pub regmap_expanded: bool,
    pub regmap_page: usize,
    pub report: Option<AudioHardwareReport>,
    pub baseline: Option<AudioBaseline>,
    pub last_snapshot: Option<PathBuf>,
    pub paths_override: Option<AudioPaths>,
    cmd_tx: Option<Sender<WorkerCmd>>,
    event_rx: Option<Receiver<WorkerEvent>>,
    worker: Option<JoinHandle<()>>,
}

impl Default for AudioTestState {
    fn default() -> Self {
        Self {
            focus: 0,
            pattern: TestPattern::Sine1kHz,
            sample_rate: SampleRate::Hz48000,
            alsa_device: AlsaDevice::PlugHw0_0,
            prewarm_ms: 0,
            master_vol: 195,
            pmdown_ms: 5000,
            gpio_override: Gpio3Pa7Override::Default,
            jack_paused: false,
            playing: false,
            play_epoch: 0,
            loading: false,
            regmap_expanded: false,
            regmap_page: 0,
            report: None,
            baseline: None,
            last_snapshot: None,
            paths_override: None,
            cmd_tx: None,
            event_rx: None,
            worker: None,
        }
    }
}

impl Drop for AudioTestState {
    fn drop(&mut self) {
        self.close_and_restore();
    }
}

impl AudioTestState {
    /// Overrides filesystem paths (used in unit tests to isolate from host `/proc`/`/sys`).
    #[cfg(test)]
    pub fn set_paths_for_test(&mut self, paths: AudioPaths) {
        self.paths_override = Some(paths);
    }

    /// Sets active playback state in unit tests without racing background worker ticks.
    #[cfg(test)]
    pub fn set_playing_for_test(&mut self, playing: bool) {
        self.play_epoch = self.play_epoch.wrapping_add(1);
        self.playing = playing;
    }

    pub fn focused_row(&self) -> AudioTestRow {
        AudioTestRow::ALL[self.focus.min(AudioTestRow::ALL.len() - 1)]
    }

    #[cfg(test)]
    pub fn has_worker(&self) -> bool {
        self.worker.is_some()
    }

    /// Number of register pages when viewing `0x12..=0x4f` (4 pages × 16 regs = 64 >= 62).
    pub const REGMAP_PAGES: usize = 4;

    pub fn step_regmap_page(&mut self, delta: isize) {
        let len = Self::REGMAP_PAGES as isize;
        self.regmap_page = (self.regmap_page as isize + delta).rem_euclid(len) as usize;
    }

    fn uses_internal_speakers(&self) -> bool {
        self.report
            .as_ref()
            .is_some_and(|r| r.mixer.internal_speakers.is_some() || r.board.uses_external_speaker_amp())
    }

    /// Starts the non-blocking audio diagnostics worker.
    ///
    /// Callers MUST pause `rayui::platform::sound::Player` before calling this so
    /// ALSA `pcm0p` is closed and idle before opening `AudioDiagSession`.
    pub fn start_worker(&mut self, prefix: &Path, simulated: bool) {
        self.close_and_restore();
        self.playing = false;
        self.play_epoch = 0;
        self.loading = true;
        self.regmap_expanded = false;
        self.regmap_page = 0;

        let mut paths = self.paths_override.clone().unwrap_or_default();
        if self.paths_override.is_none() {
            paths.snapshot_log = prefix.join("device/diagnostics/audio-snapshots.log");
        }
        let use_simulated = simulated && self.paths_override.is_none();

        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (event_tx, event_rx) = mpsc::channel();
        self.cmd_tx = Some(cmd_tx);
        self.event_rx = Some(event_rx);

        let handle = thread::Builder::new()
            .name("diag-audio".into())
            .spawn(move || {
                if use_simulated {
                    run_simulated_worker(paths, cmd_rx, event_tx);
                } else {
                    run_hardware_worker(paths, cmd_rx, event_tx);
                }
            })
            .ok();
        self.worker = handle;
    }

    /// Stops playback, restores hardware baseline 100%, and joins the worker thread.
    pub fn close_and_restore(&mut self) {
        if let Some(tx) = self.cmd_tx.take() {
            let _ = tx.send(WorkerCmd::Shutdown);
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
        self.event_rx = None;
        self.playing = false;
        self.play_epoch = 0;
        self.loading = false;
        self.gpio_override = Gpio3Pa7Override::Default;
        self.jack_paused = false;
    }

    fn send(&self, cmd: WorkerCmd) {
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(cmd);
        }
    }

    /// Polls pending worker updates without blocking the render thread.
    pub fn poll(&mut self) -> (bool, Vec<String>, Option<PathBuf>) {
        let Some(rx) = &self.event_rx else {
            return (false, Vec::new(), None);
        };
        let mut changed = false;
        let mut errors = Vec::new();
        let mut saved_path = None;

        while let Ok(ev) = rx.try_recv() {
            changed = true;
            match ev {
                WorkerEvent::Update(update) => {
                    let WorkerUpdate {
                        report,
                        baseline,
                        playing,
                        play_epoch,
                        gpio_override,
                        jack_paused,
                    } = *update;
                    self.loading = false;
                    // Ignore stale worker snapshots from before the latest Play/Stop command.
                    if play_epoch == self.play_epoch {
                        self.playing = playing;
                    }
                    self.gpio_override = gpio_override;
                    self.jack_paused = jack_paused;
                    if let Some(master) = &report.mixer.master {
                        self.master_vol = master.value.clamp(0, 255) as u8;
                    }
                    if let Some(pm) = report.pmdown_time_ms {
                        self.pmdown_ms = pm;
                    }
                    self.report = Some(report);
                    self.baseline = Some(baseline);
                }
                WorkerEvent::PlaybackFinished(epoch) => {
                    if epoch == self.play_epoch {
                        self.playing = false;
                    }
                }
                WorkerEvent::Error(msg) => {
                    errors.push(msg);
                }
                WorkerEvent::SnapshotSaved(path) => {
                    self.last_snapshot = Some(path.clone());
                    saved_path = Some(path);
                }
                WorkerEvent::BaselineRestored => {
                    self.gpio_override = Gpio3Pa7Override::Default;
                    self.jack_paused = false;
                }
            }
        }

        (changed, errors, saved_path)
    }

    pub fn step_pattern(&mut self, delta: isize) {
        let all = TestPattern::ALL;
        let idx = all.iter().position(|&p| p == self.pattern).unwrap_or(0) as isize;
        self.pattern = all[(idx + delta).rem_euclid(all.len() as isize) as usize];
    }

    pub fn step_sample_rate(&mut self, delta: isize) {
        let all = SampleRate::ALL;
        let idx = all.iter().position(|&r| r == self.sample_rate).unwrap_or(0) as isize;
        self.sample_rate = all[(idx + delta).rem_euclid(all.len() as isize) as usize];
    }

    pub fn step_alsa_device(&mut self, delta: isize) {
        let all = AlsaDevice::ALL;
        let idx = all.iter().position(|&d| d == self.alsa_device).unwrap_or(0) as isize;
        self.alsa_device = all[(idx + delta).rem_euclid(all.len() as isize) as usize];
    }

    pub fn toggle_prewarm(&mut self) {
        self.prewarm_ms = if self.prewarm_ms == 0 { 150 } else { 0 };
    }

    pub fn trigger_play(&mut self) {
        self.play_epoch = self.play_epoch.wrapping_add(1);
        let epoch = self.play_epoch;
        self.playing = true;
        self.send(WorkerCmd::Play {
            epoch,
            pattern: self.pattern,
            device: self.alsa_device,
            synth: SynthOptions {
                sample_rate: self.sample_rate,
                prewarm_ms: self.prewarm_ms,
            },
        });
    }

    pub fn stop_playback(&mut self) {
        self.play_epoch = self.play_epoch.wrapping_add(1);
        let epoch = self.play_epoch;
        self.playing = false;
        self.send(WorkerCmd::Stop { epoch });
    }

    pub fn save_snapshot(&self) {
        self.send(WorkerCmd::SaveSnapshot);
    }

    pub fn reset_baseline(&mut self) {
        self.send(WorkerCmd::ResetBaseline);
    }
}

pub fn pattern_label(pat: TestPattern) -> T {
    match pat {
        TestPattern::Sine1kHz => T::AudioTestPat1k,
        TestPattern::Sine440Hz => T::AudioTestPat440,
        TestPattern::DoReMi => T::AudioTestPatDoReMi,
        TestPattern::ConfirmChime => T::AudioTestPatConfirm,
        TestPattern::PowerCutClicks5x => T::AudioTestPatCutClicks,
        TestPattern::Max2PopRepro => T::AudioTestPatMax2Pop,
        TestPattern::Silence5s => T::AudioTestPatSilence5s,
        TestPattern::LeftChannel => T::AudioTestPatLeft,
        TestPattern::RightChannel => T::AudioTestPatRight,
        TestPattern::ContinuousTone => T::AudioTestPatContinuous,
    }
}

fn run_hardware_worker(
    paths: AudioPaths,
    cmd_rx: Receiver<WorkerCmd>,
    event_tx: Sender<WorkerEvent>,
) {
    let cards = gizlet_launcher::diagnostics::audio::list_cards(&paths);
    let card = gizlet_launcher::usb_audio::onboard_card_from(&paths.asound_dir)
        .or_else(|| {
            cards
                .iter()
                .find(|c| {
                    !c.driver.eq_ignore_ascii_case("USB-Audio")
                        && !c.id.eq_ignore_ascii_case("Loopback")
                })
                .map(|c| c.index)
        })
        .or_else(|| cards.first().map(|c| c.index))
        .unwrap_or(0);
    let mut session = AudioDiagSession::open(paths, card);
    let _ = session.ensure_jack_listener();

    let mut gpio_override = Gpio3Pa7Override::Default;
    let mut was_playing = false;
    let mut play_epoch = 0_u64;

    let send_update = |session: &mut AudioDiagSession,
                       gpio_override: Gpio3Pa7Override,
                       play_epoch: u64|
     -> bool {
        let report = session.inspect_hardware();
        let playing = session.playback().is_playing();
        event_tx
            .send(WorkerEvent::Update(Box::new(WorkerUpdate {
                report,
                baseline: session.baseline().clone(),
                playing,
                play_epoch,
                gpio_override,
                jack_paused: session.is_jack_service_paused(),
            })))
            .is_ok()
    };

    if !send_update(&mut session, gpio_override, play_epoch) {
        let _ = session.restore();
        return;
    }

    loop {
        let poll_wait = if session.playback().is_playing() {
            Duration::from_millis(200)
        } else {
            Duration::from_millis(350)
        };
        let cmd = match cmd_rx.recv_timeout(poll_wait) {
            Ok(cmd) => Some(cmd),
            Err(mpsc::RecvTimeoutError::Timeout) => None,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };

        let had_cmd = cmd.is_some();
        let mut immediate_refresh = false;
        if let Some(cmd) = cmd {
            match cmd {
                WorkerCmd::Shutdown => break,
                WorkerCmd::SetMux(mux) => {
                    if let Err(err) = session.set_playback_mux(&mux) {
                        let _ = event_tx.send(WorkerEvent::Error(err.to_string()));
                    }
                    immediate_refresh = true;
                }
                WorkerCmd::SetInternalSpeakers(on) => {
                    if let Err(err) = session.set_internal_speakers(on) {
                        let _ = event_tx.send(WorkerEvent::Error(err.to_string()));
                    }
                    immediate_refresh = true;
                }
                WorkerCmd::SetGpio3Pa7(mode) => {
                    let res = match mode {
                        Gpio3Pa7Override::Default => {
                            session.release_gpio3_pa7_override();
                            Ok(())
                        }
                        Gpio3Pa7Override::ForceLo => session.set_gpio3_pa7_override(false),
                        Gpio3Pa7Override::ForceHi => session.set_gpio3_pa7_override(true),
                    };
                    match res {
                        Ok(()) => gpio_override = mode,
                        Err(err) => {
                            let _ = event_tx.send(WorkerEvent::Error(err.to_string()));
                        }
                    }
                    immediate_refresh = true;
                }
                WorkerCmd::SetMaster(vol) => {
                    if let Err(err) = session.set_master_volume(vol) {
                        let _ = event_tx.send(WorkerEvent::Error(err.to_string()));
                    }
                    immediate_refresh = true;
                }
                WorkerCmd::SetPmdown(ms) => {
                    if let Err(err) = session.set_pmdown_time(ms) {
                        let _ = event_tx.send(WorkerEvent::Error(err.to_string()));
                    }
                    immediate_refresh = true;
                }
                WorkerCmd::SetJackPaused(paused) => {
                    let res = if paused {
                        session.pause_jack_service()
                    } else {
                        session.resume_jack_service()
                    };
                    if let Err(err) = res {
                        let _ = event_tx.send(WorkerEvent::Error(err.to_string()));
                    }
                    immediate_refresh = true;
                }
                WorkerCmd::Play {
                    epoch,
                    pattern,
                    device,
                    synth,
                } => {
                    play_epoch = epoch;
                    let pop_cfg =
                        (pattern == TestPattern::Max2PopRepro).then_some(PopReproConfig {
                            alsa_device: device,
                            synth,
                            ..PopReproConfig::default()
                        });
                    session
                        .playback()
                        .play_pattern(pattern, device, synth, card, pop_cfg);
                    was_playing = true;
                    immediate_refresh = true;
                }
                WorkerCmd::Stop { epoch } => {
                    play_epoch = epoch;
                    session.playback().cancel();
                    was_playing = false;
                    immediate_refresh = true;
                }
                WorkerCmd::ResetBaseline => {
                    if let Err(err) = session.restore() {
                        let _ = event_tx.send(WorkerEvent::Error(err.to_string()));
                    } else {
                        gpio_override = Gpio3Pa7Override::Default;
                        let _ = event_tx.send(WorkerEvent::BaselineRestored);
                    }
                    immediate_refresh = true;
                }
                WorkerCmd::SaveSnapshot => {
                    match session.save_snapshot() {
                        Ok(path) => {
                            let _ = event_tx.send(WorkerEvent::SnapshotSaved(path));
                        }
                        Err(err) => {
                            let _ = event_tx.send(WorkerEvent::Error(err.to_string()));
                        }
                    }
                    immediate_refresh = true;
                }
            }
        }

        if let Some(err) = session.playback().take_last_error() {
            let _ = event_tx.send(WorkerEvent::Error(err));
        }
        let now_playing = session.playback().is_playing();
        if was_playing && !now_playing {
            let _ = event_tx.send(WorkerEvent::PlaybackFinished(play_epoch));
            immediate_refresh = true;
        }
        was_playing = now_playing;

        if (immediate_refresh || !had_cmd) && !send_update(&mut session, gpio_override, play_epoch)
        {
            break;
        }
    }

    let _ = session.restore();
}

fn simulated_rk817_registers() -> Rk817Regmap {
    let mut registers = BTreeMap::new();
    let sample = [
        (0x12, 0x01),
        (0x13, 0x00),
        (0x14, 0x00),
        (0x15, 0x0f),
        (0x2e, 0x03),
        (0x2f, 0x20),
        (0x30, 0x02),
        (0x31, 0x3c),
        (0x32, 0x3c),
        (0x38, 0x00),
        (0x3b, 0x00),
        (0x3c, 0x00),
        (0x3d, 0xe0),
        (0x3e, 0x0f),
        (0x3f, 0x08),
        (0x40, 0xa5),
        (0x41, 0x03),
        (0x42, 0x48),
        (0x43, 0x00),
        (0x44, 0x00),
        (0x45, 0x04),
        (0x46, 0x00),
        (0x47, 0x40),
        (0x48, 0x00),
        (0x4a, 0x02),
        (0x4b, 0x00),
        (0x4d, 0x02),
        (0x4f, 0x21),
    ];
    for (k, v) in sample {
        registers.insert(k, v);
    }
    Rk817Regmap {
        source_path: Some(PathBuf::from("/sys/kernel/debug/regmap/0-0020/registers")),
        registers,
    }
}

fn run_simulated_worker(
    paths: AudioPaths,
    cmd_rx: Receiver<WorkerCmd>,
    event_tx: Sender<WorkerEvent>,
) {
    let baseline = AudioBaseline {
        card: 0,
        playback_mux: Some(PlaybackMux::Hp),
        internal_speakers: Some(true),
        master_volume: Some(195),
        pmdown_time_ms: Some(5000),
        jack_service_was_active: Some(true),
    };
    let mut mux = PlaybackMux::Hp;
    let mut int_spk = true;
    let mut master_vol = 195_u8;
    let mut pmdown_ms = 5000_i32;
    let mut jack_paused = false;
    let mut gpio_override = Gpio3Pa7Override::Default;
    let mut play_epoch = 0_u64;
    let mut play_until: Option<(Instant, u32)> = None;

    let build_report = |mux: &PlaybackMux,
                        int_spk: bool,
                        master_vol: u8,
                        pmdown_ms: i32,
                        jack_paused: bool,
                        gpio_override: Gpio3Pa7Override,
                        playing: Option<u32>|
     -> AudioHardwareReport {
        let db = -95.625 + (f32::from(master_vol) / 255.0) * 95.625;
        let ext_high = match gpio_override {
            Gpio3Pa7Override::Default => int_spk,
            Gpio3Pa7Override::ForceLo => false,
            Gpio3Pa7Override::ForceHi => true,
        };
        AudioHardwareReport {
            timestamp_utc: format_utc_timestamp(SystemTime::now()),
            board: BoardModel::R36Max2,
            card: Some(AlsaCard {
                index: 0,
                id: "R36MAX2".into(),
                driver: "simple-card".into(),
                name: "R36MAX2".into(),
            }),
            mixer: MixerState {
                playback_mux: Some(mux.clone()),
                playback_mux_items: vec!["HP".into(), "SPK".into()],
                internal_speakers: Some(int_spk),
                master: Some(MixerVolume {
                    value: i64::from(master_vol),
                    min: 0,
                    max: 255,
                    db: Some(db),
                    switch_on: None,
                }),
                dac: Some(MixerVolume {
                    value: 255,
                    min: 0,
                    max: 255,
                    db: Some(0.0),
                    switch_on: None,
                }),
                controls: Vec::new(),
            },
            jack_inserted: Some(false),
            jack_transitions: 0,
            jack_service_active: Some(!jack_paused),
            gpio_hp_det: Some(DebugGpioPin {
                bank: Some(2),
                offset: Some(22),
                global: 86,
                label: "Headphones".into(),
                direction: GpioDirection::In,
                level_high: Some(false),
                active_low: false,
                raw_line: "gpio-86 (|Headphones) in lo IRQ".into(),
            }),
            gpio_ext_amp: Some(DebugGpioPin {
                bank: Some(3),
                offset: Some(7),
                global: 103,
                label: "Internal Speakers".into(),
                direction: GpioDirection::Out,
                level_high: Some(ext_high),
                active_low: false,
                raw_line: format!(
                    "gpio-103 (|Internal Speakers) out {}",
                    if ext_high { "hi" } else { "lo" }
                ),
            }),
            clk_i2s1_out: Some(gizlet_launcher::diagnostics::audio::ClockSummaryEntry {
                name: "clk_i2s1_out".into(),
                enable_cnt: u32::from(playing.is_some()),
                prepare_cnt: u32::from(playing.is_some()),
                rate_hz: playing.map_or(12_288_000, |r| u64::from(r) * 256),
            }),
            pcm_status: PcmSubstreamInfo {
                state: if playing.is_some() {
                    "RUNNING".into()
                } else {
                    "closed".into()
                },
                format: playing.map(|_| "S16_LE".into()),
                channels: playing.map(|_| 2),
                rate_hz: playing,
                period_size: playing.map(|_| 1024),
                buffer_size: playing.map(|_| 4096),
                raw_status: String::new(),
                raw_hw_params: String::new(),
            },
            pmdown_time_ms: Some(pmdown_ms),
            rk817: Some(simulated_rk817_registers()),
        }
    };

    let _ = event_tx.send(WorkerEvent::Update(Box::new(WorkerUpdate {
        report: build_report(
            &mux,
            int_spk,
            master_vol,
            pmdown_ms,
            jack_paused,
            gpio_override,
            None,
        ),
        baseline: baseline.clone(),
        playing: false,
        play_epoch,
        gpio_override,
        jack_paused,
    })));

    loop {
        if let Some((until, _)) = play_until {
            if Instant::now() >= until {
                play_until = None;
                let _ = event_tx.send(WorkerEvent::PlaybackFinished(play_epoch));
            }
        }
        let cmd = match cmd_rx.recv_timeout(Duration::from_millis(250)) {
            Ok(cmd) => Some(cmd),
            Err(mpsc::RecvTimeoutError::Timeout) => None,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        if let Some(cmd) = cmd {
            match cmd {
                WorkerCmd::Shutdown => break,
                WorkerCmd::SetMux(m) => mux = m,
                WorkerCmd::SetInternalSpeakers(on) => int_spk = on,
                WorkerCmd::SetGpio3Pa7(mode) => gpio_override = mode,
                WorkerCmd::SetMaster(v) => master_vol = v,
                WorkerCmd::SetPmdown(ms) => pmdown_ms = ms,
                WorkerCmd::SetJackPaused(p) => jack_paused = p,
                WorkerCmd::Play {
                    epoch,
                    pattern,
                    synth,
                    ..
                } => {
                    play_epoch = epoch;
                    let secs = match pattern {
                        TestPattern::ConfirmChime => 0.4,
                        TestPattern::Silence5s => 5.0,
                        TestPattern::ContinuousTone => 30.0,
                        _ => 1.6,
                    };
                    play_until = Some((
                        Instant::now() + Duration::from_secs_f32(secs),
                        synth.sample_rate.as_hz(),
                    ));
                }
                WorkerCmd::Stop { epoch } => {
                    play_epoch = epoch;
                    play_until = None;
                }
                WorkerCmd::ResetBaseline => {
                    mux = PlaybackMux::Hp;
                    int_spk = true;
                    master_vol = 195;
                    pmdown_ms = 5000;
                    jack_paused = false;
                    gpio_override = Gpio3Pa7Override::Default;
                    let _ = event_tx.send(WorkerEvent::BaselineRestored);
                }
                WorkerCmd::SaveSnapshot => {
                    let rep = build_report(
                        &mux,
                        int_spk,
                        master_vol,
                        pmdown_ms,
                        jack_paused,
                        gpio_override,
                        play_until.map(|(_, r)| r),
                    );
                    match write_snapshot_report(&paths.snapshot_log, &rep) {
                        Ok(()) => {
                            let _ = event_tx
                                .send(WorkerEvent::SnapshotSaved(paths.snapshot_log.clone()));
                        }
                        Err(err) => {
                            let _ = event_tx.send(WorkerEvent::Error(err.to_string()));
                        }
                    }
                }
            }
        }
        let rep = build_report(
            &mux,
            int_spk,
            master_vol,
            pmdown_ms,
            jack_paused,
            gpio_override,
            play_until.map(|(_, r)| r),
        );
        if event_tx
            .send(WorkerEvent::Update(Box::new(WorkerUpdate {
                report: rep,
                baseline: baseline.clone(),
                playing: play_until.is_some(),
                play_epoch,
                gpio_override,
                jack_paused,
            })))
            .is_err()
        {
            break;
        }
    }
}

impl App {
    /// Opens `Page::AudioTest`. Actual ALSA device release + worker startup is
    /// coordinated by [`Self::sync_audio_diag`] so `Player::set_paused(true)`
    /// always completes before opening `AudioDiagSession`.
    pub(crate) fn open_audio_test(&mut self) {
        self.sounds.clear();
        self.push(Page::AudioTest);
    }

    /// Synchronizes `rayui::platform::sound::Player` pause state with `Page::AudioTest`.
    ///
    /// Guarantees the critical ALSA handoff invariant:
    /// - Entry: `player.set_paused(true)` completes synchronously BEFORE `AudioDiagSession` opens.
    /// - Exit: `AudioDiagSession` stops playback, restores 100%, and drops BEFORE `player.set_paused(false)`.
    pub fn sync_audio_diag(&mut self, player: &mut Player) -> Option<bool> {
        let wants_diag = self.page() == Page::AudioTest;
        if wants_diag && !self.audio_diag_player_paused {
            player.set_paused(true);
            self.audio_diag_player_paused = true;
            self.sounds.clear();
            let simulated = self.snapshot.as_ref().is_some_and(|s| s.simulated);
            self.audio_test.start_worker(&self.prefix, simulated);
            self.revision += 1;
            Some(true)
        } else if !wants_diag && self.audio_diag_player_paused {
            self.audio_test.close_and_restore();
            player.set_paused(false);
            self.audio_diag_player_paused = false;
            self.revision += 1;
            Some(false)
        } else {
            None
        }
    }

    pub fn audio_diag_player_paused(&self) -> bool {
        self.audio_diag_player_paused
    }

    pub(crate) fn update_audio_test(&mut self) {
        if self.page() != Page::AudioTest {
            return;
        }
        let (changed, errors, saved) = self.audio_test.poll();
        if changed {
            self.revision += 1;
        }
        for err in errors {
            self.toast(T::Failed.fmt(self.lang(), &[&err]));
        }
        if let Some(path) = saved {
            let display = path.to_string_lossy();
            self.toast(T::AudioTestSnapshotSaved.fmt(self.lang(), &[&display]));
        }
    }

    pub(crate) fn audio_test_input(&mut self, input: &Input) {
        if input.pressed.is_empty() {
            return;
        }
        let len = AudioTestRow::ALL.len();
        self.revision += 1;
        for &a in &input.pressed {
            match a {
                Action::Up => {
                    self.audio_test.focus = (self.audio_test.focus + len - 1) % len;
                }
                Action::Down => {
                    self.audio_test.focus = (self.audio_test.focus + 1) % len;
                }
                Action::L => self.audio_test.step_regmap_page(-1),
                Action::R => self.audio_test.step_regmap_page(1),
                Action::Left | Action::Right => {
                    let step = if a == Action::Left { -1 } else { 1 };
                    self.adjust_audio_test_row(step);
                }
                Action::A => self.activate_audio_test_row(),
                Action::B => {
                    if self.audio_test.playing {
                        self.audio_test.stop_playback();
                    } else {
                        self.pages.pop();
                        return;
                    }
                }
                Action::X => self.audio_test.save_snapshot(),
                Action::Y => {
                    self.audio_test.reset_baseline();
                    self.toast(self.t(T::AudioTestResetDone));
                }
                _ => {}
            }
        }
    }

    fn adjust_audio_test_row(&mut self, step: isize) {
        match self.audio_test.focused_row() {
            AudioTestRow::PlayStop => {}
            AudioTestRow::Route => self.toggle_audio_route(),
            AudioTestRow::Gpio3Pa7 => {
                let next = self.audio_test.gpio_override.step(step);
                self.audio_test.gpio_override = next;
                self.audio_test.send(WorkerCmd::SetGpio3Pa7(next));
            }
            AudioTestRow::Master => {
                let cur = i32::from(self.audio_test.master_vol);
                let next = (cur + step as i32 * 5).clamp(0, 255) as u8;
                self.audio_test.master_vol = next;
                self.audio_test.send(WorkerCmd::SetMaster(next));
            }
            AudioTestRow::Pattern => self.audio_test.step_pattern(step),
            AudioTestRow::SampleRate => self.audio_test.step_sample_rate(step),
            AudioTestRow::AlsaDevice => self.audio_test.step_alsa_device(step),
            AudioTestRow::Prewarm => self.audio_test.toggle_prewarm(),
            AudioTestRow::PmdownTime => self.toggle_pmdown_time(),
            AudioTestRow::JackService => self.toggle_jack_service(),
            AudioTestRow::RegmapView => {
                if self.audio_test.regmap_expanded {
                    self.audio_test.step_regmap_page(step);
                } else {
                    self.audio_test.regmap_expanded = true;
                }
            }
        }
    }

    fn activate_audio_test_row(&mut self) {
        match self.audio_test.focused_row() {
            AudioTestRow::PlayStop => {
                if self.audio_test.playing {
                    self.audio_test.stop_playback();
                } else {
                    self.audio_test.trigger_play();
                }
            }
            AudioTestRow::Route => self.toggle_audio_route(),
            AudioTestRow::Gpio3Pa7 => {
                let next = self.audio_test.gpio_override.step(1);
                self.audio_test.gpio_override = next;
                self.audio_test.send(WorkerCmd::SetGpio3Pa7(next));
            }
            AudioTestRow::Master
            | AudioTestRow::Pattern
            | AudioTestRow::SampleRate
            | AudioTestRow::AlsaDevice => self.audio_test.trigger_play(),
            AudioTestRow::Prewarm => self.audio_test.toggle_prewarm(),
            AudioTestRow::PmdownTime => self.toggle_pmdown_time(),
            AudioTestRow::JackService => self.toggle_jack_service(),
            AudioTestRow::RegmapView => {
                self.audio_test.regmap_expanded = !self.audio_test.regmap_expanded;
            }
        }
    }

    fn toggle_audio_route(&mut self) {
        if self.audio_test.uses_internal_speakers() {
            let cur = self
                .audio_test
                .report
                .as_ref()
                .and_then(|r| r.mixer.internal_speakers)
                .unwrap_or(true);
            let next = !cur;
            if let Some(rep) = &mut self.audio_test.report {
                rep.mixer.internal_speakers = Some(next);
            }
            self.audio_test.send(WorkerCmd::SetInternalSpeakers(next));
        } else {
            let cur = self
                .audio_test
                .report
                .as_ref()
                .and_then(|r| r.mixer.playback_mux.clone())
                .unwrap_or(PlaybackMux::Spk);
            let next = match cur {
                PlaybackMux::Spk => PlaybackMux::Hp,
                _ => PlaybackMux::Spk,
            };
            if let Some(rep) = &mut self.audio_test.report {
                rep.mixer.playback_mux = Some(next.clone());
            }
            self.audio_test.send(WorkerCmd::SetMux(next));
        }
    }

    fn toggle_pmdown_time(&mut self) {
        let next = if self.audio_test.pmdown_ms == 150 {
            5000
        } else {
            150
        };
        self.audio_test.pmdown_ms = next;
        if let Some(rep) = &mut self.audio_test.report {
            rep.pmdown_time_ms = Some(next);
        }
        self.audio_test.send(WorkerCmd::SetPmdown(next));
    }

    fn toggle_jack_service(&mut self) {
        let next = !self.audio_test.jack_paused;
        self.audio_test.jack_paused = next;
        self.audio_test.send(WorkerCmd::SetJackPaused(next));
    }
}
