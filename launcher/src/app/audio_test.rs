//! Interactive state and non-blocking ALSA/RK817 worker for `Page::AudioTest`.

use super::{App, Page};
use crate::i18n::T;
use crate::input::{Action, Input};
use gizlet_launcher::diagnostics::audio::{
    write_snapshot_report, AlsaCard, AlsaDevice, AudioBaseline, AudioDiagSession,
    AudioHardwareReport, AudioPaths, PcmSubstreamInfo, PopReproConfig, Rk817Regmap, SampleRate,
    SynthOptions, TestPattern,
};
use gizlet_launcher::diagnostics::{format_utc_timestamp, BoardModel, DebugGpioPin, GpioDirection};
use gizlet_launcher::mixer::{MixerState, MixerVolume, PlaybackMux};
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
    Dac,
    LineOut,
    SpeakerSwitch,
    Headphone,
    Boost,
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
    SetSpeakerSwitch(bool),
    SetGpio3Pa7(Gpio3Pa7Override),
    SetMaster { vol: u8, seq: u64 },
    SetDac { vol: i64, seq: u64 },
    SetLineOut { vol: i64, seq: u64 },
    SetHeadphone { vol: i64, seq: u64 },
    SetBoost { db: f32, seq: u64 },
    SetPmdown(i32),
    SetJackPaused(bool),
    CommitTuningBaseline {
        line_out: Option<i64>,
        boost_db: Option<f32>,
        seq: u64,
    },
    Play {
        epoch: u64,
        pattern: TestPattern,
        device: AlsaDevice,
        synth: SynthOptions,
    },
    Stop {
        epoch: u64,
    },
    ResetBaseline {
        seq: u64,
    },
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
    ack_mixer_seq: u64,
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
    pub dac_vol: i64,
    pub line_out_vol: i64,
    pub headphone_vol: i64,
    pub boost_db: f32,
    master_edited: bool,
    mixer_seq: u64,
    ack_mixer_seq: u64,
    pending_save: bool,
    line_out_edited: bool,
    boost_edited: bool,
    pub pmdown_ms: i32,
    pub gpio_override: Gpio3Pa7Override,
    pub jack_paused: bool,
    pub playing: bool,
    play_epoch: u64,
    pub loading: bool,
    pub regmap_expanded: bool,
    pub regmap_page: usize,
    /// Dynamic rows-per-page measured by `ui::audio_test` from the active screen height.
    pub controls_per_page: std::cell::Cell<usize>,
    pub pending_exit_tuning: Option<gizlet_launcher::audio_tuning::AudioTuning>,
    /// Onboard logical volume captured right before entering Audio Diagnostics
    /// so saving tuning on exit reapplies the new curve at the original slider level.
    pub pre_diag_onboard_volume: Option<f32>,
    pub report: Option<AudioHardwareReport>,
    pub baseline: Option<AudioBaseline>,
    pub last_snapshot: Option<PathBuf>,
    pub paths_override: Option<AudioPaths>,
    cmd_tx: Option<Sender<WorkerCmd>>,
    event_rx: Option<Receiver<WorkerEvent>>,
    worker: Option<JoinHandle<()>>,
    closing_rx: Option<Receiver<()>>,
    closing_worker: Option<JoinHandle<()>>,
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
            dac_vol: 63,
            line_out_vol: 31,
            headphone_vol: 7,
            boost_db: 0.0,
            master_edited: false,
            mixer_seq: 0,
            ack_mixer_seq: 0,
            pending_save: false,
            line_out_edited: false,
            boost_edited: false,
            pmdown_ms: 5000,
            gpio_override: Gpio3Pa7Override::Default,
            jack_paused: false,
            playing: false,
            play_epoch: 0,
            loading: false,
            regmap_expanded: false,
            regmap_page: 0,
            controls_per_page: std::cell::Cell::new(0),
            pending_exit_tuning: None,
            pre_diag_onboard_volume: None,
            report: None,
            baseline: None,
            last_snapshot: None,
            paths_override: None,
            cmd_tx: None,
            event_rx: None,
            worker: None,
            closing_rx: None,
            closing_worker: None,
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

    /// Returns the latest optimistic mixer sequence number (used in unit tests).
    #[cfg(test)]
    pub fn mixer_seq_for_test(&self) -> u64 {
        self.mixer_seq
    }

    /// Queues a synthetic worker update for unit tests (e.g. stale in-flight reports).
    #[cfg(test)]
    pub fn inject_worker_update_for_test(&mut self, report: AudioHardwareReport, ack_mixer_seq: u64) {
        let (tx, rx) = mpsc::channel();
        let _ = tx.send(WorkerEvent::Update(Box::new(WorkerUpdate {
            report,
            baseline: self.baseline.clone().unwrap_or_default(),
            playing: self.playing,
            play_epoch: self.play_epoch,
            gpio_override: self.gpio_override,
            jack_paused: self.jack_paused,
            ack_mixer_seq,
        })));
        self.event_rx = Some(rx);
    }

    /// Simulates a delayed asynchronous shutdown in unit tests; releasing the returned
    /// sender completes the shutdown on the next `sync_audio_diag` call.
    #[cfg(test)]
    pub fn inject_delayed_close_for_test(&mut self) -> mpsc::Sender<()> {
        if let Some(tx) = self.cmd_tx.take() {
            let _ = tx.send(WorkerCmd::Shutdown);
        }
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
        let (tx, rx) = mpsc::channel();
        self.closing_rx = Some(rx);
        tx
    }

    fn next_mixer_seq(&mut self) -> u64 {
        self.mixer_seq = self.mixer_seq.saturating_add(1);
        self.mixer_seq
    }

    /// Returns true when the detected hardware exposes RK817 routing/regmap details.
    pub fn is_rk817_view(&self) -> bool {
        let Some(rep) = self.report.as_ref() else {
            return true;
        };
        rep.rk817.is_some()
            || rep.mixer.playback_mux.is_some()
            || rep.mixer.internal_speakers.is_some()
            || (rep.mixer.controls.is_empty() && rep.mixer.dac.is_none() && rep.mixer.line_out.is_none())
    }

    /// Returns the hardware-adapted control rows visible for the active report.
    pub fn visible_rows(&self) -> Vec<AudioTestRow> {
        let Some(rep) = self.report.as_ref() else {
            return AudioTestRow::ALL.to_vec();
        };
        let rk817 = self.is_rk817_view();
        let mut rows = Vec::with_capacity(14);
        rows.push(AudioTestRow::PlayStop);
        if rk817 {
            rows.push(AudioTestRow::Route);
            if rep.board.uses_external_speaker_amp() || rep.gpio_ext_amp.is_some() || rep.rk817.is_some() {
                rows.push(AudioTestRow::Gpio3Pa7);
            }
        }
        if rep.mixer.master.is_some() || (rk817 && rep.mixer.dac.is_none()) {
            rows.push(AudioTestRow::Master);
        }
        if rep.mixer.dac.is_some() && rep.mixer.master.is_none() {
            rows.push(AudioTestRow::Dac);
        }
        if rep.mixer.line_out.is_some() {
            rows.push(AudioTestRow::LineOut);
        }
        if rep.mixer.speaker.is_some() && rep.mixer.internal_speakers.is_none() {
            rows.push(AudioTestRow::SpeakerSwitch);
        }
        if rep.mixer.headphone.is_some() {
            rows.push(AudioTestRow::Headphone);
        }
        if rep.boost_max_db.is_some() {
            rows.push(AudioTestRow::Boost);
        }
        rows.extend_from_slice(&[
            AudioTestRow::Pattern,
            AudioTestRow::SampleRate,
            AudioTestRow::AlsaDevice,
            AudioTestRow::Prewarm,
            AudioTestRow::PmdownTime,
            AudioTestRow::JackService,
            AudioTestRow::RegmapView,
        ]);
        rows
    }

    /// Returns true when the current diagnostic page exposes at least one
    /// tunable setting that can be persisted via `START`.
    pub fn can_save_tuning(&self) -> bool {
        self.report.as_ref().is_some_and(|r| {
            r.mixer.line_out.is_some()
                || r.boost_max_db.is_some()
                || r.mixer.master.as_ref().and_then(|m| m.db).is_some()
        })
    }

    pub fn focused_row(&self) -> AudioTestRow {
        let rows = self.visible_rows();
        rows[self.focus.min(rows.len() - 1)]
    }

    pub fn has_worker(&self) -> bool {
        self.worker.is_some()
    }

    /// Number of register pages when viewing `0x12..=0x4f` (4 pages × 16 regs = 64 >= 62).
    pub const REGMAP_PAGES: usize = 4;

    /// Number of pages in the right-hand bottom detail card (RK817 regmap or ALSA controls).
    pub fn detail_pages(&self) -> usize {
        if self.is_rk817_view() {
            return Self::REGMAP_PAGES;
        }
        let count = self.report.as_ref().map_or(0, |r| r.mixer.controls.len());
        let measured = self.controls_per_page.get();
        let per_page = if measured > 0 {
            measured
        } else if self.regmap_expanded {
            14
        } else {
            7
        };
        count.div_ceil(per_page).max(1)
    }

    pub fn step_regmap_page(&mut self, delta: isize) {
        let len = self.detail_pages() as isize;
        self.regmap_page = (self.regmap_page as isize + delta).rem_euclid(len) as usize;
    }

    fn uses_internal_speakers(&self) -> bool {
        self.report
            .as_ref()
            .is_some_and(|r| r.mixer.internal_speakers.is_some() || r.board.uses_external_speaker_amp())
    }

    /// Starts the non-blocking audio diagnostics worker.
    ///
    /// Starts the audio diagnostic worker off the UI thread. Any prior UI `Player`
    /// (and any still-restoring previous worker) is released/joined inside the worker
    /// thread BEFORE opening `AudioDiagSession` so ALSA `pcm0p` is never contended and
    /// the UI thread never blocks on entering `Page::AudioTest`.
    pub fn start_worker(&mut self, prefix: &Path, simulated: bool, prev_player: Option<Player>) {
        if let Some(tx) = self.cmd_tx.take() {
            let _ = tx.send(WorkerCmd::Shutdown);
        }
        let prev_worker = self.worker.take();
        self.closing_rx = None;
        let prev_closing = self.closing_worker.take();
        self.playing = false;
        self.play_epoch = 0;
        self.loading = true;
        self.regmap_expanded = false;
        self.regmap_page = 0;
        self.pending_exit_tuning = None;
        self.master_edited = false;
        self.mixer_seq = 0;
        self.ack_mixer_seq = 0;
        self.pending_save = false;
        self.line_out_edited = false;
        self.boost_edited = false;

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
                drop(prev_player);
                if let Some(h) = prev_closing {
                    let _ = h.join();
                }
                if let Some(h) = prev_worker {
                    let _ = h.join();
                }
                if use_simulated {
                    run_simulated_worker(paths, cmd_rx, event_tx);
                } else {
                    run_hardware_worker(paths, cmd_rx, event_tx);
                }
            })
            .ok();
        self.worker = handle;
    }

    /// Signals shutdown and joins the worker off-thread; returns `true` when already closed.
    pub fn begin_close_and_restore(&mut self) -> bool {
        if let Some(tx) = self.cmd_tx.take() {
            let _ = tx.send(WorkerCmd::Shutdown);
        }
        if let Some(handle) = self.worker.take() {
            let (done_tx, done_rx) = mpsc::channel();
            let prev_closing = self.closing_worker.take();
            self.closing_rx = Some(done_rx);
            self.closing_worker = thread::Builder::new()
                .name("diag-audio-close".into())
                .spawn(move || {
                    if let Some(prev) = prev_closing {
                        let _ = prev.join();
                    }
                    let _ = handle.join();
                    let _ = done_tx.send(());
                })
                .ok();
            return false;
        }
        if self.closing_rx.is_some() {
            return self.poll_close_done();
        }
        self.finish_close_state();
        true
    }

    pub fn is_closing(&self) -> bool {
        self.closing_rx.is_some()
    }

    pub fn poll_close_done(&mut self) -> bool {
        let Some(rx) = &self.closing_rx else {
            return true;
        };
        match rx.try_recv() {
            Ok(()) | Err(mpsc::TryRecvError::Disconnected) => {
                self.closing_rx = None;
                if let Some(h) = self.closing_worker.take() {
                    let _ = h.join();
                }
                self.finish_close_state();
                true
            }
            Err(mpsc::TryRecvError::Empty) => false,
        }
    }

    fn finish_close_state(&mut self) {
        // Drain any final acknowledged worker update (e.g. from a queued SetMaster
        // processed right before Shutdown) before discarding the event channel.
        let _ = self.poll();
        self.event_rx = None;
        self.playing = false;
        self.play_epoch = 0;
        self.loading = false;
        self.gpio_override = Gpio3Pa7Override::Default;
        self.jack_paused = false;
    }

    /// Stops playback, restores hardware baseline 100%, and joins the worker thread (used on Drop).
    pub fn close_and_restore(&mut self) {
        if let Some(tx) = self.cmd_tx.take() {
            let _ = tx.send(WorkerCmd::Shutdown);
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
        self.closing_rx = None;
        if let Some(handle) = self.closing_worker.take() {
            let _ = handle.join();
        }
        self.finish_close_state();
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
                        ack_mixer_seq,
                    } = *update;
                    self.loading = false;
                    // Ignore stale worker snapshots from before the latest Play/Stop command.
                    if play_epoch == self.play_epoch {
                        self.playing = playing;
                    }
                    self.ack_mixer_seq = self.ack_mixer_seq.max(ack_mixer_seq);
                    self.gpio_override = gpio_override;
                    self.jack_paused = jack_paused;
                    if self.ack_mixer_seq >= self.mixer_seq {
                        if let Some(master) = &report.mixer.master {
                            self.master_vol = master.value.clamp(0, 255) as u8;
                        }
                        if let Some(dac) = &report.mixer.dac {
                            self.dac_vol = dac.value;
                        }
                        if let Some(lo) = &report.mixer.line_out {
                            self.line_out_vol = lo.value;
                        }
                        if let Some(hp) = &report.mixer.headphone {
                            self.headphone_vol = hp.value;
                        }
                        if let Some(boost) = report.boost_gain_db {
                            self.boost_db = boost;
                        }
                    }
                    if let Some(pm) = report.pmdown_time_ms {
                        self.pmdown_ms = pm;
                    }
                    self.report = Some(report);
                    self.baseline = Some(baseline);
                    let len = self.visible_rows().len();
                    if self.focus >= len {
                        self.focus = len.saturating_sub(1);
                    }
                    let pages = self.detail_pages();
                    if self.regmap_page >= pages {
                        self.regmap_page = pages.saturating_sub(1);
                    }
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
        self.master_edited = false;
        self.pending_save = false;
        self.line_out_edited = false;
        self.boost_edited = false;
        let seq = self.next_mixer_seq();
        self.send(WorkerCmd::ResetBaseline { seq });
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
        TestPattern::DualToneLoud => T::AudioTestPatDualToneLoud,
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
    let mut ack_mixer_seq = 0_u64;

    let send_update = |session: &mut AudioDiagSession,
                       gpio_override: Gpio3Pa7Override,
                       play_epoch: u64,
                       ack_mixer_seq: u64|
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
                ack_mixer_seq,
            })))
            .is_ok()
    };

    if !send_update(&mut session, gpio_override, play_epoch, ack_mixer_seq) {
        let _ = session.restore();
        return;
    }

    loop {
        // Block completely when idle so `Page::AudioTest` never spawns `amixer`
        // or bumps `app.revision` every 350 ms; poll at 200 ms only while playing.
        let cmd = if session.playback().is_playing() || was_playing {
            match cmd_rx.recv_timeout(Duration::from_millis(200)) {
                Ok(cmd) => Some(cmd),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match cmd_rx.recv() {
                Ok(cmd) => Some(cmd),
                Err(_) => break,
            }
        };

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
                WorkerCmd::SetSpeakerSwitch(on) => {
                    if let Err(err) = session.set_speaker_switch(on) {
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
                WorkerCmd::SetMaster { vol, seq } => {
                    if let Err(err) = session.set_master_volume(vol) {
                        let _ = event_tx.send(WorkerEvent::Error(err.to_string()));
                    }
                    ack_mixer_seq = ack_mixer_seq.max(seq);
                    immediate_refresh = true;
                }
                WorkerCmd::SetDac { vol, seq } => {
                    if let Err(err) = session.set_dac_volume(vol) {
                        let _ = event_tx.send(WorkerEvent::Error(err.to_string()));
                    }
                    ack_mixer_seq = ack_mixer_seq.max(seq);
                    immediate_refresh = true;
                }
                WorkerCmd::SetLineOut { vol, seq } => {
                    if let Err(err) = session.set_line_out_volume(vol) {
                        let _ = event_tx.send(WorkerEvent::Error(err.to_string()));
                    }
                    ack_mixer_seq = ack_mixer_seq.max(seq);
                    immediate_refresh = true;
                }
                WorkerCmd::SetHeadphone { vol, seq } => {
                    if let Err(err) = session.set_headphone_volume(vol) {
                        let _ = event_tx.send(WorkerEvent::Error(err.to_string()));
                    }
                    ack_mixer_seq = ack_mixer_seq.max(seq);
                    immediate_refresh = true;
                }
                WorkerCmd::SetBoost { db, seq } => {
                    if let Err(err) = session.set_boost_gain_db(db) {
                        let _ = event_tx.send(WorkerEvent::Error(err.to_string()));
                    }
                    ack_mixer_seq = ack_mixer_seq.max(seq);
                    immediate_refresh = true;
                }
                WorkerCmd::CommitTuningBaseline {
                    line_out,
                    boost_db,
                    seq,
                } => {
                    if let Err(err) = session.commit_tuning_baseline(line_out, boost_db) {
                        let _ = event_tx.send(WorkerEvent::Error(err.to_string()));
                    }
                    ack_mixer_seq = ack_mixer_seq.max(seq);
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
                    session.playback().cancel();
                    // Suspend PipeWire only for direct hw/plughw access; resume
                    // it when testing `default` so the filter-chain actually plays.
                    session.set_pipewire_suspended(device != AlsaDevice::Default);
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
                WorkerCmd::ResetBaseline { seq } => {
                    if let Err(err) = session.restore() {
                        let _ = event_tx.send(WorkerEvent::Error(err.to_string()));
                    } else {
                        gpio_override = Gpio3Pa7Override::Default;
                        let _ = event_tx.send(WorkerEvent::BaselineRestored);
                    }
                    ack_mixer_seq = ack_mixer_seq.max(seq);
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

        if (immediate_refresh || now_playing)
            && !send_update(&mut session, gpio_override, play_epoch, ack_mixer_seq)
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
    let mut baseline = AudioBaseline {
        card: 0,
        playback_mux: Some(PlaybackMux::Hp),
        internal_speakers: Some(true),
        master_volume: Some(195),
        boost_gain_db: Some(0.0),
        pmdown_time_ms: Some(5000),
        jack_service_was_active: Some(true),
        ..AudioBaseline::default()
    };
    let mut mux = PlaybackMux::Hp;
    let mut int_spk = true;
    let mut master_vol = 195_u8;
    let mut boost_db = 0.0_f32;
    let mut pmdown_ms = 5000_i32;
    let mut jack_paused = false;
    let mut gpio_override = Gpio3Pa7Override::Default;
    let mut play_epoch = 0_u64;
    let mut ack_mixer_seq = 0_u64;
    let mut play_until: Option<(Instant, u32)> = None;

    let build_report = |mux: &PlaybackMux,
                        int_spk: bool,
                        master_vol: u8,
                        boost_db: f32,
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
                speaker: None,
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
                line_out: None,
                headphone: None,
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
            audio_clock: Some(gizlet_launcher::diagnostics::audio::ClockSummaryEntry {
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
            boost_gain_db: Some(boost_db),
            boost_max_db: Some(gizlet_launcher::pipewire::BOOST_MAX_DB),
            pipewire_sink: Some("Gizlet Onboard Audio · 48 kHz".into()),
            pipewire_suspended: false,
        }
    };

    let _ = event_tx.send(WorkerEvent::Update(Box::new(WorkerUpdate {
        report: build_report(
            &mux,
            int_spk,
            master_vol,
            boost_db,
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
        ack_mixer_seq,
    })));

    loop {
        let mut changed = false;
        if let Some((until, _)) = play_until {
            if Instant::now() >= until {
                play_until = None;
                changed = true;
                let _ = event_tx.send(WorkerEvent::PlaybackFinished(play_epoch));
            }
        }
        let cmd = if play_until.is_some() {
            match cmd_rx.recv_timeout(Duration::from_millis(200)) {
                Ok(cmd) => Some(cmd),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match cmd_rx.recv() {
                Ok(cmd) => Some(cmd),
                Err(_) => break,
            }
        };
        if let Some(cmd) = cmd {
            changed = true;
            match cmd {
                WorkerCmd::Shutdown => break,
                WorkerCmd::SetMux(m) => mux = m,
                WorkerCmd::SetInternalSpeakers(on) => int_spk = on,
                WorkerCmd::SetSpeakerSwitch(on) => int_spk = on,
                WorkerCmd::SetGpio3Pa7(mode) => gpio_override = mode,
                WorkerCmd::SetMaster { vol, seq } => {
                    master_vol = vol;
                    ack_mixer_seq = ack_mixer_seq.max(seq);
                }
                WorkerCmd::SetDac { seq, .. }
                | WorkerCmd::SetLineOut { seq, .. }
                | WorkerCmd::SetHeadphone { seq, .. } => {
                    ack_mixer_seq = ack_mixer_seq.max(seq);
                }
                WorkerCmd::SetBoost { db, seq } => {
                    boost_db = db.clamp(
                        gizlet_launcher::pipewire::BOOST_MIN_DB,
                        gizlet_launcher::pipewire::BOOST_MAX_DB,
                    );
                    ack_mixer_seq = ack_mixer_seq.max(seq);
                }
                WorkerCmd::CommitTuningBaseline {
                    boost_db: saved_boost,
                    seq,
                    ..
                } => {
                    if let Some(b) = saved_boost {
                        baseline.boost_gain_db = Some(b);
                        boost_db = b;
                    }
                    ack_mixer_seq = ack_mixer_seq.max(seq);
                }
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
                WorkerCmd::ResetBaseline { seq } => {
                    mux = PlaybackMux::Hp;
                    int_spk = true;
                    master_vol = 195;
                    boost_db = baseline.boost_gain_db.unwrap_or(0.0);
                    pmdown_ms = 5000;
                    jack_paused = false;
                    gpio_override = Gpio3Pa7Override::Default;
                    ack_mixer_seq = ack_mixer_seq.max(seq);
                    let _ = event_tx.send(WorkerEvent::BaselineRestored);
                }
                WorkerCmd::SaveSnapshot => {
                    if !changed && play_until.is_none() {
            continue;
        }
        let rep = build_report(
                        &mux,
                        int_spk,
                        master_vol,
                        boost_db,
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
        if !changed && play_until.is_none() {
            continue;
        }
        let rep = build_report(
            &mux,
            int_spk,
            master_vol,
            boost_db,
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
                ack_mixer_seq,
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
        self.capture_pre_diag_volume();
        self.push(Page::AudioTest);
    }

    fn capture_pre_diag_volume(&mut self) {
        let external_active = self.cast.active_audio_name().is_some()
            || self.snapshot.as_ref().is_some_and(|s| {
                s.usb_audio.is_some()
                    || s.bluetooth
                        .as_ref()
                        .ok()
                        .and_then(|bt| bt.active_audio_label())
                        .is_some()
            });
        self.audio_test.pre_diag_onboard_volume = if external_active {
            None
        } else {
            self.snapshot
                .as_ref()
                .and_then(|s| s.volume.as_ref().ok())
                .copied()
        };
    }

    /// Synchronizes `rayui::platform::sound::Player` pause state with `Page::AudioTest`
    /// without blocking the UI thread:
    /// - Entry: moves the existing `Player` to the `diag-audio` thread so its ALSA release
    ///   finishes off-thread strictly BEFORE `AudioDiagSession` opens.
    /// - Exit: signals `Shutdown` and joins `AudioDiagSession::restore()` off-thread before
    ///   re-enabling UI audio and reapplying saved speaker tuning.
    /// - Re-entry during an in-flight shutdown finishes draining the shutdown first (so the
    ///   previous `AudioDiagSession` releases ALSA cleanly), then immediately starts a new worker.
    pub fn sync_audio_diag(&mut self, player: &mut Player) -> Option<bool> {
        let wants_diag = self.page() == Page::AudioTest;
        if self.audio_test.is_closing() {
            if !self.audio_test.poll_close_done() {
                return None;
            }
            if !wants_diag {
                player.set_paused(false);
                self.audio_diag_player_paused = false;
                self.finalize_audio_diag_exit();
                return Some(false);
            }
            // Re-entered while the previous diagnostics session was shutting down:
            // flush any deferred tuning save, then immediately spin up a fresh worker.
            if self.audio_test.pending_save {
                self.audio_test.pending_save = false;
                self.save_audio_test_tuning();
            }
            let prev_player = std::mem::take(player);
            self.audio_diag_player_paused = true;
            self.sounds.clear();
            let simulated = self.snapshot.as_ref().is_some_and(|s| s.simulated);
            self.audio_test.start_worker(&self.prefix, simulated, Some(prev_player));
            self.revision += 1;
            return Some(true);
        }
        if wants_diag && !self.audio_diag_player_paused {
            let prev_player = std::mem::take(player);
            self.audio_diag_player_paused = true;
            self.sounds.clear();
            self.capture_pre_diag_volume();
            let simulated = self.snapshot.as_ref().is_some_and(|s| s.simulated);
            self.audio_test.start_worker(&self.prefix, simulated, Some(prev_player));
            self.revision += 1;
            Some(true)
        } else if !wants_diag && self.audio_diag_player_paused {
            if !self.audio_test.begin_close_and_restore() {
                return None;
            }
            player.set_paused(false);
            self.audio_diag_player_paused = false;
            self.finalize_audio_diag_exit();
            Some(false)
        } else {
            None
        }
    }

    fn finalize_audio_diag_exit(&mut self) {
        if self.audio_test.pending_save {
            self.audio_test.pending_save = false;
            self.save_audio_test_tuning();
        }
        let pre_vol = self.audio_test.pre_diag_onboard_volume.take();
        if let Some(saved) = self.audio_test.pending_exit_tuning.take() {
            self.notify_audio_tuning(saved);
            self.system.send(crate::system::Request::SetAudioTuningAt {
                tuning: saved,
                volume: pre_vol,
            });
        }
        self.system.send(crate::system::Request::RefreshAudioTuning);
        self.revision += 1;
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
        if self.audio_test.pending_save
            && self.audio_test.ack_mixer_seq >= self.audio_test.mixer_seq
        {
            self.audio_test.pending_save = false;
            self.save_audio_test_tuning();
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
        let len = self.audio_test.visible_rows().len().max(1);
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
                Action::Start => self.save_audio_test_tuning(),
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
                self.audio_test.master_edited = true;
                let seq = self.audio_test.next_mixer_seq();
                self.audio_test.send(WorkerCmd::SetMaster { vol: next, seq });
            }
            AudioTestRow::Dac => {
                let (min, max) = self
                    .audio_test
                    .report
                    .as_ref()
                    .and_then(|r| r.mixer.dac.as_ref())
                    .map_or((0, 63), |v| (v.min, v.max));
                let delta = if max - min > 100 { step as i64 * 5 } else { step as i64 };
                let next = (self.audio_test.dac_vol + delta).clamp(min, max);
                self.audio_test.dac_vol = next;
                let seq = self.audio_test.next_mixer_seq();
                self.audio_test.send(WorkerCmd::SetDac { vol: next, seq });
            }
            AudioTestRow::LineOut => {
                let (min, max) = self
                    .audio_test
                    .report
                    .as_ref()
                    .and_then(|r| r.mixer.line_out.as_ref())
                    .map_or((0, 31), |v| (v.min, v.max));
                let next = (self.audio_test.line_out_vol + step as i64).clamp(min, max);
                self.audio_test.line_out_vol = next;
                self.audio_test.line_out_edited = true;
                let seq = self.audio_test.next_mixer_seq();
                self.audio_test.send(WorkerCmd::SetLineOut { vol: next, seq });
            }
            AudioTestRow::SpeakerSwitch => self.toggle_speaker_switch(),
            AudioTestRow::Headphone => {
                let (min, max) = self
                    .audio_test
                    .report
                    .as_ref()
                    .and_then(|r| r.mixer.headphone.as_ref())
                    .map_or((0, 7), |v| (v.min, v.max));
                let next = (self.audio_test.headphone_vol + step as i64).clamp(min, max);
                self.audio_test.headphone_vol = next;
                let seq = self.audio_test.next_mixer_seq();
                self.audio_test.send(WorkerCmd::SetHeadphone { vol: next, seq });
            }
            AudioTestRow::Boost => {
                let max_db = self
                    .audio_test
                    .report
                    .as_ref()
                    .and_then(|r| r.boost_max_db)
                    .unwrap_or(gizlet_launcher::pipewire::BOOST_LEGACY_MAX_DB);
                let next = ((self.audio_test.boost_db + step as f32).round())
                    .clamp(gizlet_launcher::pipewire::BOOST_MIN_DB, max_db);
                self.audio_test.boost_db = next;
                self.audio_test.boost_edited = true;
                let seq = self.audio_test.next_mixer_seq();
                self.audio_test.send(WorkerCmd::SetBoost { db: next, seq });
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
            AudioTestRow::SpeakerSwitch => self.toggle_speaker_switch(),
            AudioTestRow::Master
            | AudioTestRow::Dac
            | AudioTestRow::LineOut
            | AudioTestRow::Headphone
            | AudioTestRow::Boost
            | AudioTestRow::Pattern
            | AudioTestRow::SampleRate
            | AudioTestRow::AlsaDevice => self.audio_test.trigger_play(),
            AudioTestRow::Prewarm => self.audio_test.toggle_prewarm(),
            AudioTestRow::PmdownTime => self.toggle_pmdown_time(),
            AudioTestRow::JackService => self.toggle_jack_service(),
            AudioTestRow::RegmapView => {
                self.audio_test.regmap_expanded = !self.audio_test.regmap_expanded;
                let pages = self.audio_test.detail_pages();
                if self.audio_test.regmap_page >= pages {
                    self.audio_test.regmap_page = pages.saturating_sub(1);
                }
            }
        }
    }

    fn toggle_speaker_switch(&mut self) {
        let cur = self
            .audio_test
            .report
            .as_ref()
            .and_then(|r| r.mixer.speaker)
            .unwrap_or(true);
        let next = !cur;
        if let Some(rep) = &mut self.audio_test.report {
            rep.mixer.speaker = Some(next);
        }
        self.audio_test.send(WorkerCmd::SetSpeakerSwitch(next));
    }

    fn save_audio_test_tuning(&mut self) {
        use gizlet_launcher::audio_tuning::{
            caps_from_mixer_with_board, snap_boost_db, snap_headroom_db_for, AudioTuning,
            BoardAudioConfig,
        };

        let Some(rep) = self.audio_test.report.as_ref() else {
            return;
        };
        let board = BoardAudioConfig::current();
        let caps = self
            .snapshot
            .as_ref()
            .and_then(|s| s.audio_tuning.as_ref())
            .map(|st| st.caps.clone())
            .unwrap_or_else(|| {
                caps_from_mixer_with_board(
                    &rep.mixer,
                    rep.boost_max_db.is_some(),
                    rep.boost_max_db
                        .unwrap_or(gizlet_launcher::pipewire::BOOST_LEGACY_MAX_DB),
                    None,
                    board.as_ref(),
                )
            });
        if !caps.has_any() {
            return;
        }
        if caps.line_out.is_none()
            && caps.has_headroom
            && self.audio_test.master_edited
            && self.audio_test.has_worker()
            && self.audio_test.ack_mixer_seq < self.audio_test.mixer_seq
        {
            // Defer until the worker acknowledges the latest queued mixer command
            // so headroom is computed from the updated ALSA dB reading, not a
            // stale report.
            self.audio_test.pending_save = true;
            return;
        }
        let mut next = self
            .audio_tuning_pending
            .clone()
            .or_else(|| self.snapshot.as_ref().and_then(|s| s.audio_tuning.as_ref()).map(|st| st.tuning.clone()))
            .unwrap_or_else(|| AudioTuning::load(&self.prefix));
        let mut commit_line_out = None;
        let mut commit_boost = None;
        let mut updated = false;
        let any_edited =
            self.audio_test.line_out_edited || self.audio_test.boost_edited || self.audio_test.master_edited;
        let headphones_active = rep.jack_inserted == Some(true);
        // Only write boost / RK817 headroom when the user actually adjusted them
        // in this session: mid-volume live playback leaves `boost_db` at 0 dB (or
        // below ceiling) and `Master` heavily attenuated, so saving them untouched
        // would silently clobber the user's configured ceiling or headroom.
        // `Line Out` is a fixed analog stage on speakers, but headphones force it
        // to full scale (`31/31`), so never save an untouched headphone bypass level
        // as speaker tuning.
        if caps.has_boost && self.audio_test.boost_edited {
            let snapped = snap_boost_db(self.audio_test.boost_db.max(0.0), caps.max_boost_db);
            self.audio_test.boost_db = f32::from(snapped);
            next.speaker_boost_max_db = Some(snapped);
            commit_boost = Some(f32::from(snapped));
            updated = true;
        }
        if let Some(lo) = &caps.line_out {
            if self.audio_test.line_out_edited || (!any_edited && !headphones_active) {
                let clamped = self
                    .audio_test
                    .line_out_vol
                    .clamp(i64::from(lo.min), i64::from(lo.max)) as u8;
                self.audio_test.line_out_vol = i64::from(clamped);
                next.line_out_level = Some(clamped);
                commit_line_out = Some(i64::from(clamped));
                updated = true;
            }
        } else if caps.has_headroom && self.audio_test.master_edited {
            if let Some(master_db) = rep.mixer.master.as_ref().and_then(|m| m.db) {
                next.speaker_headroom_db =
                    Some(snap_headroom_db_for((-master_db).max(0.0), caps.min_headroom_db));
                updated = true;
            }
        }
        if !updated {
            return;
        }
        match self.commit_audio_tuning(next, &caps, false) {
            Ok(saved) => {
                self.audio_test.master_edited = false;
                self.audio_test.pending_save = false;
                self.audio_test.line_out_edited = false;
                self.audio_test.boost_edited = false;
                self.audio_test.pending_exit_tuning = Some(saved);
                let seq = self.audio_test.next_mixer_seq();
                self.audio_test.send(WorkerCmd::CommitTuningBaseline {
                    line_out: commit_line_out,
                    boost_db: commit_boost,
                    seq,
                });
                self.toast(self.t(T::AudioTuningSaved));
            }
            Err(err) => {
                self.toast(T::Failed.fmt(self.lang(), &[&err]));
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
