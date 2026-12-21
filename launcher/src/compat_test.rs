//! The Launcher-side driver for `gizlet test`.
//!
//! It injects the same Actions that a controller would produce, observes the
//! resulting page and focused Settings row, and persists every transition.
//! The runner intentionally stays in the Launcher process because a handoff to
//! a game ends this process and the session starts it again from the state file.

use crate::app::{
    search::StoreListRow, App, Category, CompatManualHud, DiagQuickJump, DiagnosticsRow, Drawer,
    HomeView, ItemId, ItemValue, Page,
};
use crate::frame_log::FrameSample;
use crate::input::{Action, Button, Input, RawPad, TextInput};
use crate::storefront::{CatalogStatus, DetailFocus, Load, Offer};
use gizlet_launcher::apps::Library;
use gizlet_launcher::compatibility::{self, BootLogSyncer, Mode, State, Status, StepResult};
use gizlet_launcher::diagnostics::audio::LocalAudioOutput;
use gizlet_launcher::store::{Error as StoreError, Store};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::UNIX_EPOCH;

const RESERVOIR_CAP: usize = 4096;
const SAVE_FINGERPRINT_MAX_BYTES: u64 = 32 * 1024 * 1024;
const CANCEL_HOLD_SECONDS: f32 = 1.0;
const STORE_JOB_MISSING_GRACE_SECS: f64 = 1.5;
const DEFAULT_SUSPEND_STATS_SUCCESS_PATH: &str = "/sys/power/suspend_stats/success";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Home,
    HomeBrowse,
    Settings,
    SettingsCategories,
    DisplayOpen,
    BrightnessDown,
    DisplayBack,
    DisplayReenter,
    BrightnessRestore,
    SoundOpen,
    VolumeDown,
    VolumeRestore,
    BatteryOpen,
    RuntimeOpen,
    StoreVisit,
    StoreBrowse,
    StoreInstall,
    AppLaunch,
    DiagnosticsOpen,
    ManualButton,
    ManualDisplay,
    ManualAudio,
    ManualHardware,
}

impl Step {
    const AUTO: [Self; 19] = [
        Self::Home,
        Self::HomeBrowse,
        Self::Settings,
        Self::SettingsCategories,
        Self::DisplayOpen,
        Self::BrightnessDown,
        Self::DisplayBack,
        Self::DisplayReenter,
        Self::BrightnessRestore,
        Self::SoundOpen,
        Self::VolumeDown,
        Self::VolumeRestore,
        Self::BatteryOpen,
        Self::RuntimeOpen,
        Self::StoreVisit,
        Self::StoreBrowse,
        Self::StoreInstall,
        Self::AppLaunch,
        Self::DiagnosticsOpen,
    ];

    const MANUAL: [Self; 4] = [
        Self::ManualButton,
        Self::ManualDisplay,
        Self::ManualAudio,
        Self::ManualHardware,
    ];

    fn is_manual(self) -> bool {
        matches!(
            self,
            Self::ManualButton | Self::ManualDisplay | Self::ManualAudio | Self::ManualHardware
        )
    }

    fn phase_label(self) -> &'static str {
        if self.is_manual() {
            "manual"
        } else {
            "auto"
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        Self::AUTO
            .into_iter()
            .chain(Self::MANUAL)
            .find(|step| step.name() == name)
    }

    fn name(self) -> &'static str {
        match self {
            Self::Home => "Launcher → 我的口袋",
            Self::HomeBrowse => "我的口袋 → 视图、筛选与搜索",
            Self::Settings => "我的口袋 → 设置",
            Self::SettingsCategories => "设置 → 遍历全部 21 个分类",
            Self::DisplayOpen => "设置 → 显示",
            Self::BrightnessDown => "显示 → 调低亮度",
            Self::DisplayBack => "显示 → 返回设置",
            Self::DisplayReenter => "显示 → 重新进入并核对亮度",
            Self::BrightnessRestore => "显示 → 恢复亮度",
            Self::SoundOpen => "设置 → 声音",
            Self::VolumeDown => "声音 → 调低音量",
            Self::VolumeRestore => "声音 → 恢复音量",
            Self::BatteryOpen => "设置 → 电池",
            Self::RuntimeOpen => "设置 → 运行时",
            Self::StoreVisit => "设置 ↔ 商店",
            Self::StoreBrowse => "商店 → 搜索并返回",
            Self::StoreInstall => "商店 → 搜索、下载并安装应用",
            Self::AppLaunch => "我的口袋 → 启动应用、存档与返回",
            Self::DiagnosticsOpen => "设置 → 硬件诊断",
            Self::ManualButton => "人工 → 按键、摇杆、震动与灯",
            Self::ManualDisplay => "人工 → 屏幕色彩与亮度",
            Self::ManualAudio => "人工 → 扬声器与耳机",
            Self::ManualHardware => "人工 → 充电与休眠唤醒",
        }
    }

    fn manual_short_title(self) -> &'static str {
        match self {
            Self::ManualButton => "按键与摇杆",
            Self::ManualDisplay => "屏幕测试",
            Self::ManualAudio => "扬声器与耳机",
            Self::ManualHardware => "充电与休眠",
            _ => self.name(),
        }
    }
}

struct FramePerformance {
    presented: u64,
    interval_us: u64,
    interval_count: u64,
    max_interval_us: u64,
    work_us: u64,
    max_work_us: u64,
    draw_us: u64,
    max_draw_us: u64,
    over_20ms: u64,
    over_33ms: u64,
    over_50ms: u64,
    intervals: Vec<u64>,
    have_previous_present: bool,
    rng_state: u64,
}

impl Default for FramePerformance {
    fn default() -> Self {
        Self {
            presented: 0,
            interval_us: 0,
            interval_count: 0,
            max_interval_us: 0,
            work_us: 0,
            max_work_us: 0,
            draw_us: 0,
            max_draw_us: 0,
            over_20ms: 0,
            over_33ms: 0,
            over_50ms: 0,
            intervals: Vec::new(),
            have_previous_present: false,
            rng_state: 0x9e37_79b9_7f4a_7c15,
        }
    }
}

impl FramePerformance {
    fn reset(&mut self) {
        *self = Self::default();
    }

    fn next_rand(&mut self) -> u64 {
        let mut x = self.rng_state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.rng_state = x;
        x.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn observe(&mut self, sample: FrameSample) {
        self.presented += 1;
        self.work_us = self.work_us.saturating_add(sample.total_us);
        self.max_work_us = self.max_work_us.max(sample.total_us);
        self.draw_us = self.draw_us.saturating_add(sample.draw_us);
        self.max_draw_us = self.max_draw_us.max(sample.draw_us);

        // dt_us is the wall-clock interval between actual EndDrawing calls.
        // The first sample establishes a baseline. Compatibility mode keeps
        // drawing continuously, so a long interval after that is a real hitch
        // and must remain visible in the stutter counts.
        if sample.dt_us == 0 {
            self.have_previous_present = false;
        } else if self.have_previous_present {
            self.interval_count += 1;
            self.interval_us = self.interval_us.saturating_add(sample.dt_us);
            self.max_interval_us = self.max_interval_us.max(sample.dt_us);
            self.over_20ms += u64::from(sample.dt_us > 20_000);
            self.over_33ms += u64::from(sample.dt_us > 33_333);
            self.over_50ms += u64::from(sample.dt_us > 50_000);
            // Algorithm R reservoir sampling gives every interval uniform
            // probability RESERVOIR_CAP / interval_count over long runs.
            if self.intervals.len() < RESERVOIR_CAP {
                self.intervals.push(sample.dt_us);
            } else {
                let slot = (self.next_rand() % self.interval_count) as usize;
                if slot < RESERVOIR_CAP {
                    self.intervals[slot] = sample.dt_us;
                }
            }
        }
        self.have_previous_present = true;
    }

    fn percentile_us(&self, percentile: usize) -> u64 {
        if self.intervals.is_empty() {
            return 0;
        }
        let mut values = self.intervals.clone();
        values.sort_unstable();
        let index = ((values.len() * percentile).div_ceil(100))
            .saturating_sub(1)
            .min(values.len() - 1);
        values[index]
    }

    fn summary(&self) -> String {
        let fps = if self.interval_us == 0 {
            0.0
        } else {
            self.interval_count as f64 * 1_000_000.0 / self.interval_us as f64
        };
        let avg_work_ms = if self.presented == 0 {
            0.0
        } else {
            self.work_us as f64 / self.presented as f64 / 1000.0
        };
        format!(
            "presented_frames={} intervals={} avg_fps={fps:.1} present_ms(p95/p99/max)={:.2}/{:.2}/{:.2} work_ms(avg/max)={avg_work_ms:.2}/{:.2} draw_ms(avg/max)={:.2}/{:.2} stutter_gt20ms={} stutter_gt33ms={} stutter_gt50ms={}",
            self.presented,
            self.interval_count,
            self.percentile_us(95) as f64 / 1000.0,
            self.percentile_us(99) as f64 / 1000.0,
            self.max_interval_us as f64 / 1000.0,
            self.max_work_us as f64 / 1000.0,
            if self.presented == 0 { 0.0 } else { self.draw_us as f64 / self.presented as f64 / 1000.0 },
            self.max_draw_us as f64 / 1000.0,
            self.over_20ms,
            self.over_33ms,
            self.over_50ms,
        )
    }
}

#[derive(Clone, Debug)]
struct StoreTarget {
    id: String,
    repo: String,
    name: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SaveFpKind {
    None,
    BeforeLaunch,
    AfterReturn,
}

fn save_fingerprint(prefix: &Path, id: &str) -> Option<String> {
    use std::hash::{Hash, Hasher};
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;

    let root = Library::new(prefix.to_path_buf()).saves(id);
    if !root.is_dir() {
        return None;
    }

    fn visit(
        path: &Path,
        root: &Path,
        hasher: &mut impl Hasher,
        remaining_bytes: &mut u64,
    ) {
        let Ok(mut entries) =
            std::fs::read_dir(path).map(|entries| entries.flatten().collect::<Vec<_>>())
        else {
            return;
        };
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
            let Ok(relative) = path.strip_prefix(root) else { continue };
            relative.to_string_lossy().hash(hasher);
            if meta.file_type().is_symlink() {
                "symlink".hash(hasher);
                continue;
            }
            meta.len().hash(hasher);
            meta.is_dir().hash(hasher);
            if let Ok(modified) = meta.modified().and_then(|t| t.duration_since(UNIX_EPOCH).map_err(std::io::Error::other)) {
                modified.as_secs().hash(hasher);
                modified.subsec_nanos().hash(hasher);
            }
            if meta.is_file() {
                if *remaining_bytes == 0 {
                    continue;
                }
                let Ok(mut file) = std::fs::OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NOFOLLOW)
                    .open(&path)
                else {
                    continue;
                };
                let mut buffer = [0u8; 8192];
                while *remaining_bytes > 0 {
                    let max_read = (buffer.len() as u64).min(*remaining_bytes) as usize;
                    match file.read(&mut buffer[..max_read]) {
                        Ok(0) => break,
                        Ok(bytes) => {
                            buffer[..bytes].hash(hasher);
                            *remaining_bytes = remaining_bytes.saturating_sub(bytes as u64);
                        }
                        Err(_) => break,
                    }
                }
            } else if meta.is_dir() {
                visit(&path, root, hasher, remaining_bytes);
            }
        }
    }

    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let mut budget = SAVE_FINGERPRINT_MAX_BYTES;
    visit(&root, &root, &mut hasher, &mut budget);
    Some(format!("{:016x}", hasher.finish()))
}

fn spawn_save_fingerprint(prefix: PathBuf, id: String) -> mpsc::Receiver<Option<String>> {
    let (tx, rx) = mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("compat-save-fp".into())
        .spawn(move || {
            let _ = tx.send(save_fingerprint(&prefix, &id));
        });
    if spawned.is_err() {
        let (fallback_tx, fallback_rx) = mpsc::channel();
        let _ = fallback_tx.send(None);
        return fallback_rx;
    }
    rx
}

fn consume_action(input: &mut Input, action: Action) {
    input.pressed.retain(|a| *a != action);
    input.repeated.retain(|a| *a != action);
    input.held.retain(|a| *a != action);
}

fn read_suspend_success(path: &Path) -> Option<u64> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
}

/// Returns `CLOCK_BOOTTIME - CLOCK_MONOTONIC` in seconds on Linux.
/// `CLOCK_BOOTTIME` advances during kernel suspend while `CLOCK_MONOTONIC`
/// pauses, making this jump immune to NTP wall-clock adjustments and `dt` clamping.
fn kernel_suspend_offset_secs() -> Option<f64> {
    #[cfg(target_os = "linux")]
    {
        let mut boot: libc::timespec = unsafe { std::mem::zeroed() };
        let mut mono: libc::timespec = unsafe { std::mem::zeroed() };
        let ok_boot = unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut boot) } == 0;
        let ok_mono = unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut mono) } == 0;
        if ok_boot && ok_mono {
            let boot_s = boot.tv_sec as f64 + boot.tv_nsec as f64 * 1e-9;
            let mono_s = mono.tv_sec as f64 + mono.tv_nsec as f64 * 1e-9;
            return Some(boot_s - mono_s);
        }
    }
    None
}

fn current_charging(app: &App) -> Option<bool> {
    let simulated = app.snapshot.as_ref().is_some_and(|s| s.simulated);
    let from_snapshot = || {
        app.snapshot
            .as_ref()
            .and_then(|s| s.battery.as_ref().ok())
            .map(|b| b.charging())
    };
    let from_telemetry = || {
        app.diagnostics
            .telemetry
            .as_ref()
            .and_then(|t| t.battery.as_ref())
            .map(|b| !b.status.eq_ignore_ascii_case("discharging"))
    };
    if !simulated && app.page() == Page::Diagnostics {
        from_telemetry().or_else(from_snapshot)
    } else {
        from_snapshot().or_else(from_telemetry)
    }
}

pub struct Runner {
    prefix: PathBuf,
    state: Option<State>,
    step: Option<Step>,
    cooldown: u8,
    manual_entered: bool,
    original_brightness: Option<f32>,
    original_volume: Option<f32>,
    cancel_requested: bool,
    cancel_hold_secs: f32,
    cancel_elapsed: f64,
    cancel_settings_restored: bool,
    step_elapsed: f64,
    last_dt: f32,
    category_index: usize,
    category_entered: bool,
    category_moved: bool,
    category_returning: bool,
    browse_phase: u8,
    manual_ready: bool,
    manual_decision: Option<&'static str>,
    pending_verdict: Option<&'static str>,
    cancelled_step: Option<(String, &'static str)>,
    diagnostics_waiting: bool,
    recovery_pending: bool,
    recovery_elapsed: f64,
    handoff_check_pending: bool,
    launch_target: Option<String>,
    launch_ready: bool,
    launch_sent: bool,
    launch_sent_elapsed: f64,
    save_fp_rx: Option<mpsc::Receiver<Option<String>>>,
    save_fp_kind: SaveFpKind,
    performance: FramePerformance,
    store_phase: u8,
    store_query_sent: bool,
    store_target: Option<StoreTarget>,
    store_installed: Vec<String>,
    store_skipped_ids: Vec<String>,
    store_job_missing_secs: f64,
    manual_item_index: usize,
    manual_signal_seen: bool,
    manual_signal_note: Option<String>,
    manual_prompted: bool,
    manual_leave_pending: bool,
    manual_failed: bool,
    manual_skipped: bool,
    manual_na_labels: Vec<&'static str>,
    manual_audio_baseline: Option<(Option<bool>, u64, Option<LocalAudioOutput>)>,
    manual_hw_charging_baseline: Option<Option<bool>>,
    manual_hw_suspend_baseline: Option<Option<u64>>,
    manual_hw_suspend_offset: Option<Option<f64>>,
    manual_hw_poll_accum: f64,
    boot_sync: BootLogSyncer,
    boot_dir_override: Option<PathBuf>,
    suspend_stats_path: PathBuf,
    poll_ipc: bool,
    allow_handoff_in_desktop: bool,
    last_boot_error_toasted: Option<String>,
}

impl Runner {
    pub fn load(prefix: PathBuf) -> Self {
        let mut runner = Self::with_options(prefix, None, PathBuf::from(DEFAULT_SUSPEND_STATS_SUCCESS_PATH), true);
        runner.recover_incomplete();
        runner
    }

    fn with_options(
        prefix: PathBuf,
        boot_dir_override: Option<PathBuf>,
        suspend_stats_path: PathBuf,
        poll_ipc: bool,
    ) -> Self {
        let state = compatibility::load(&prefix).ok().flatten();
        Self {
            prefix,
            original_brightness: state
                .as_ref()
                .and_then(|s| s.original_brightness.as_deref())
                .and_then(|value| value.parse().ok()),
            original_volume: state
                .as_ref()
                .and_then(|s| s.original_volume.as_deref())
                .and_then(|value| value.parse().ok()),
            state,
            step: None,
            cooldown: 0,
            manual_entered: false,
            cancel_requested: false,
            cancel_hold_secs: 0.0,
            cancel_elapsed: 0.0,
            cancel_settings_restored: false,
            step_elapsed: 0.0,
            last_dt: 1.0 / 60.0,
            category_index: 0,
            category_entered: false,
            category_moved: false,
            category_returning: false,
            browse_phase: 0,
            manual_ready: false,
            manual_decision: None,
            pending_verdict: None,
            cancelled_step: None,
            diagnostics_waiting: false,
            recovery_pending: false,
            recovery_elapsed: 0.0,
            handoff_check_pending: false,
            launch_target: None,
            launch_ready: false,
            launch_sent: false,
            launch_sent_elapsed: 0.0,
            save_fp_rx: None,
            save_fp_kind: SaveFpKind::None,
            performance: FramePerformance::default(),
            store_phase: 0,
            store_query_sent: false,
            store_target: None,
            store_installed: Vec::new(),
            store_skipped_ids: Vec::new(),
            store_job_missing_secs: 0.0,
            manual_item_index: 0,
            manual_signal_seen: false,
            manual_signal_note: None,
            manual_prompted: false,
            manual_leave_pending: false,
            manual_failed: false,
            manual_skipped: false,
            manual_na_labels: Vec::new(),
            manual_audio_baseline: None,
            manual_hw_charging_baseline: None,
            manual_hw_suspend_baseline: None,
            manual_hw_suspend_offset: None,
            manual_hw_poll_accum: 0.0,
            boot_sync: BootLogSyncer::new(),
            boot_dir_override,
            suspend_stats_path,
            poll_ipc,
            allow_handoff_in_desktop: false,
            last_boot_error_toasted: None,
        }
    }

    pub fn active(&self) -> bool {
        self.state
            .as_ref()
            .is_some_and(|s| !self.recovery_pending && matches!(s.status, Status::Running | Status::Cancelling))
    }

    /// Flushes any queued background boot-partition log write before handing
    /// off to an app or exiting the Launcher process.
    pub fn flush_boot_log(&self) {
        self.boot_sync.flush();
    }

    pub fn poll_request(&mut self, app: Option<&mut App>) {
        if !self.poll_ipc {
            return;
        }
        if compatibility::take_cancel() && self.active() {
            self.begin_cancel(app, "收到取消请求，恢复亮度和音量");
            return;
        }
        if self.active() {
            if compatibility::take_request().is_some() {
                self.log_action("拒绝", "已有兼容性测试运行，忽略重叠启动请求");
            }
            return;
        }
        let Some(mode) = compatibility::take_request() else {
            return;
        };
        self.start(mode, app);
    }

    fn begin_cancel(&mut self, app: Option<&mut App>, reason: &str) {
        if self.cancel_requested {
            return;
        }
        self.cancel_requested = true;
        self.cancel_elapsed = 0.0;
        self.cancel_settings_restored = false;
        self.cancel_hold_secs = 0.0;
        let step_info = self
            .step
            .take()
            .map(|step| (step.name().to_owned(), step.phase_label()))
            .or_else(|| {
                self.state.as_ref().and_then(|state| {
                    let name = state.current_step.clone()?;
                    let phase = Step::from_name(&name)
                        .map(Step::phase_label)
                        .unwrap_or(match state.mode {
                            Mode::Manual => "manual",
                            Mode::Auto => "auto",
                        });
                    Some((name, phase))
                })
            });
        self.cancelled_step = step_info;
        self.save_fp_rx = None;
        self.save_fp_kind = SaveFpKind::None;
        if let Some(state) = self.state.as_mut() {
            state.status = Status::Cancelling;
            let _ = compatibility::save(&self.prefix, state);
        }
        if let Some(app) = app {
            app.set_compat_hud(None);
            app.toast("正在取消兼容性测试并恢复设置...");
        }
        self.log_milestone("取消", reason);
    }

    fn start(&mut self, mode: Mode, app: Option<&mut App>) {
        // Drain any prior run's background boot write before clearing the data log.
        self.boot_sync.flush();
        let run_id = format!("run-{}", compatibility::timestamp());
        let count = match mode {
            Mode::Auto => Step::AUTO.len(),
            Mode::Manual => Step::MANUAL.len(),
        };
        let mut state = State::new(run_id, mode, count);
        if self.poll_ipc {
            let _ = compatibility::take_verdict();
        }
        let _ = compatibility::save(&self.prefix, &mut state);
        let _ = compatibility::clear_log_data(&self.prefix, &state);
        self.state = Some(state);
        self.step = None;
        self.cooldown = 0;
        self.manual_entered = false;
        self.manual_ready = false;
        self.manual_decision = None;
        self.pending_verdict = None;
        self.step_elapsed = 0.0;
        self.category_index = 0;
        self.category_entered = false;
        self.category_moved = false;
        self.category_returning = false;
        self.browse_phase = 0;
        self.performance.reset();
        self.diagnostics_waiting = false;
        self.store_phase = 0;
        self.store_query_sent = false;
        self.store_target = None;
        self.store_installed.clear();
        self.store_skipped_ids.clear();
        self.store_job_missing_secs = 0.0;
        self.manual_item_index = 0;
        self.manual_signal_seen = false;
        self.manual_signal_note = None;
        self.manual_prompted = false;
        self.manual_leave_pending = false;
        self.manual_failed = false;
        self.manual_skipped = false;
        self.manual_na_labels.clear();
        self.reset_manual_baselines();
        self.handoff_check_pending = false;
        self.launch_target = None;
        self.launch_ready = false;
        self.launch_sent = false;
        self.launch_sent_elapsed = 0.0;
        self.save_fp_rx = None;
        self.save_fp_kind = SaveFpKind::None;
        self.recovery_elapsed = 0.0;
        self.original_brightness = None;
        self.original_volume = None;
        self.cancel_requested = false;
        self.cancel_hold_secs = 0.0;
        self.cancel_elapsed = 0.0;
        self.cancel_settings_restored = false;
        self.cancelled_step = None;
        self.last_boot_error_toasted = None;
        if let Some(app) = app {
            app.set_compat_hud(None);
            app.toast("兼容性测试已开始（长按 Start+Select 取消）");
        }
        self.log_milestone("开始测试", "模式已启动；每步记录页面、焦点、结果与帧间隔");
    }

    fn reset_manual_baselines(&mut self) {
        self.manual_audio_baseline = None;
        self.manual_hw_charging_baseline = None;
        self.manual_hw_suspend_baseline = None;
        self.manual_hw_suspend_offset = None;
        self.manual_hw_poll_accum = 0.0;
    }

    fn recover_incomplete(&mut self) {
        let Some(state) = self.state.take() else {
            return;
        };
        if !matches!(state.status, Status::Running | Status::Cancelling) {
            self.state = Some(state);
            self.cleanup_installed();
            return;
        }

        // A game handoff is the one expected process boundary. The normal
        // return marker is consumed in main.rs and recorded before Runner is
        // constructed, so this step can resume instead of being mislabelled as
        // a crash.
        if state.status == Status::Running
            && state.current_step.as_deref() == Some(Step::AppLaunch.name())
            && state.handoff_returned
        {
            self.handoff_check_pending = true;
            self.state = Some(state);
            return;
        }

        // Keep the saved reversible values until App exists. The first frame
        // restores them before recording the interrupted step.
        self.recovery_pending = true;
        self.state = Some(state);
    }

    pub fn recover_with_app(&mut self, app: &mut App) {
        if !self.recovery_pending {
            return;
        }
        if (self.original_brightness.is_some() || self.original_volume.is_some())
            && app.snapshot.is_none()
        {
            return;
        }
        app.set_compat_hud(None);
        app.restore_compatibility_settings(self.original_brightness, self.original_volume);
        self.cleanup_installed();
        if let Some(mut state) = self.state.take() {
            let name = state.current_step.clone().unwrap_or_else(|| "未开始的步骤".into());
            state.steps.push(StepResult {
                name: name.clone(),
                phase: "recovery".into(),
                status: "interrupted".into(),
                detail: "Launcher 重启，已恢复亮度和音量后中断测试".into(),
                started_at: state.updated_at.clone(),
                ended_at: Some(compatibility::timestamp()),
                duration_ms: 0,
                expected: "重启后先恢复可逆设置".into(),
                actual: "已提交恢复请求".into(),
            });
            state.status = Status::Interrupted;
            state.current_step = None;
            state.expected_app = None;
            state.handoff_returned = false;
            state.handoff_exit_code = None;
            state.handoff_auto_ended = false;
            state.handoff_pass = 0;
            let _ = compatibility::save(&self.prefix, &mut state);
            self.state = Some(state);
            self.log_milestone("恢复", &format!("上一步中断并已清理：{name}"));
            self.boot_sync.flush();
        }
        self.recovery_pending = false;
    }

    fn abort_recovery_without_snapshot(&mut self) {
        self.cleanup_installed();
        if let Some(mut state) = self.state.take() {
            let name = state.current_step.clone().unwrap_or_else(|| "未开始的步骤".into());
            state.steps.push(StepResult {
                name: name.clone(),
                phase: "recovery".into(),
                status: "interrupted".into(),
                detail: "Launcher 重启后系统状态快照未在 5 秒内返回，未能确认恢复设置".into(),
                started_at: state.updated_at.clone(),
                ended_at: Some(compatibility::timestamp()),
                duration_ms: 0,
                expected: "系统状态可用后恢复亮度和音量".into(),
                actual: "状态快照超时".into(),
            });
            state.status = Status::Interrupted;
            state.current_step = None;
            state.expected_app = None;
            state.handoff_returned = false;
            state.handoff_exit_code = None;
            state.handoff_auto_ended = false;
            state.handoff_pass = 0;
            let _ = compatibility::save(&self.prefix, &mut state);
            self.state = Some(state);
            self.log_milestone("恢复", &format!("{name}：系统状态快照超时"));
            self.boot_sync.flush();
        }
        self.recovery_pending = false;
    }

    fn current_step(&self) -> Option<Step> {
        let state = self.state.as_ref()?;
        if let Some(name) = state.current_step.as_deref() {
            if let Some(step) = Step::from_name(name) {
                return Some(step);
            }
        }
        let index = state.step_index;
        match state.mode {
            Mode::Manual => Step::MANUAL.get(index).copied(),
            Mode::Auto => Step::AUTO.get(index).copied(),
        }
    }

    fn begin_step(&mut self) {
        let Some(step) = self.current_step() else {
            let done_msg = match self.state.as_ref().map(|s| s.mode) {
                Some(Mode::Manual) => "人工测试步骤完成",
                _ => "自动测试步骤完成",
            };
            self.finish(Status::Completed, done_msg);
            return;
        };
        if self.step == Some(step) {
            return;
        }
        self.step = Some(step);
        self.step_elapsed = 0.0;
        self.category_entered = false;
        self.category_moved = false;
        self.category_returning = false;
        self.browse_phase = 0;
        self.diagnostics_waiting = false;
        if matches!(step, Step::StoreBrowse | Step::StoreInstall) {
            self.store_query_sent = false;
        }
        if step == Step::StoreInstall {
            self.store_phase = 0;
            self.store_target = None;
            self.store_installed.clear();
            self.store_skipped_ids.clear();
            self.store_job_missing_secs = 0.0;
        }
        if step == Step::AppLaunch {
            self.launch_target = None;
            self.launch_ready = false;
            self.launch_sent = false;
            self.launch_sent_elapsed = 0.0;
            self.save_fp_rx = None;
            self.save_fp_kind = SaveFpKind::None;
        }
        self.manual_entered = false;
        self.manual_ready = false;
        self.manual_decision = if step.is_manual() {
            self.pending_verdict.take()
        } else {
            None
        };
        self.manual_item_index = 0;
        self.manual_signal_seen = false;
        self.manual_signal_note = None;
        self.manual_prompted = false;
        self.manual_leave_pending = false;
        self.manual_failed = false;
        self.manual_skipped = false;
        self.manual_na_labels.clear();
        self.reset_manual_baselines();
        self.performance.reset();
        if let Some(state) = self.state.as_mut() {
            state.current_step = Some(step.name().into());
            let _ = compatibility::save(&self.prefix, state);
        }
        self.log_milestone("开始", step.name());
    }

    pub fn before_frame(&mut self, input: &mut Input, pad: &mut RawPad, app: &mut App, dt: f32) {
        self.last_dt = dt.max(0.001);
        self.poll_request(Some(app));
        if let Some(error) = self.boot_sync.poll_error() {
            if self.last_boot_error_toasted.as_deref() != Some(error.as_str()) {
                app.toast(format!("兼容性测试写卡失败：{error}"));
                self.last_boot_error_toasted = Some(error);
            }
        }
        if self.recovery_pending {
            self.recovery_elapsed += f64::from(dt);
            if self.recovery_elapsed > 5.0 && app.snapshot.is_none() {
                self.abort_recovery_without_snapshot();
                return;
            }
            self.recover_with_app(app);
            if self.recovery_pending {
                return;
            }
        }
        if !self.active() {
            app.set_compat_hud(None);
            return;
        }

        // Handheld cancel combo: hold Start + Select for CANCEL_HOLD_SECONDS.
        // Checked before Runner injects actions or processes verdicts.
        let cancel_combo_held = (pad.down(Button::Start) && pad.down(Button::Select))
            || (input.held(Action::Start) && input.held(Action::Select));
        if cancel_combo_held {
            consume_action(input, Action::Start);
            consume_action(input, Action::Select);
            self.cancel_hold_secs += dt;
            if !self.cancel_requested && self.cancel_hold_secs >= CANCEL_HOLD_SECONDS {
                self.begin_cancel(Some(app), "手柄长按 Start+Select 取消，恢复亮度和音量");
            }
        } else {
            self.cancel_hold_secs = 0.0;
        }

        if self.poll_ipc {
            if let Some(verdict) = compatibility::take_verdict() {
                let decision = match verdict.as_str() {
                    "passed" => "passed",
                    "failed" => "failed",
                    "skipped" => "skipped",
                    _ => unreachable!(),
                };
                if self.manual_ready && self.manual_entered {
                    self.manual_decision = Some(decision);
                    self.log_action("人工判定", &format!("收到 {verdict}，应用到当前人工页面"));
                } else {
                    self.pending_verdict = Some(decision);
                    self.log_action("人工判定", &format!("收到 {verdict}，等当前人工页面显示后应用"));
                }
            }
        }

        if self.cancel_requested {
            app.set_compat_hud(None);
            self.handle_cancel_frame(input, app, dt);
            return;
        }

        self.begin_step();
        if !self.active() {
            app.set_compat_hud(None);
            return;
        }

        self.step_elapsed += f64::from(dt);
        let step = match self.step {
            Some(step) => step,
            None => return,
        };

        // Never time out a human actively inspecting a manual step; only bound
        // automated steps and automatic navigation *to* a manual page.
        let enforce_timeout = !step.is_manual() || !self.manual_entered;
        if enforce_timeout {
            let timeout = if step == Step::StoreInstall { 180.0 } else { 30.0 };
            if self.step_elapsed > timeout {
                app.set_compat_hud(None);
                app.restore_compatibility_settings(self.original_brightness, self.original_volume);
                app.dismiss_compatibility_dialog();
                self.log_milestone("清理", "步骤超时，先恢复亮度和音量");
                self.fail_current(
                    "步骤超时",
                    "预期页面和焦点在限定时间内到达",
                    app.page().name(),
                );
                return;
            }
        }

        // Poll non-blocking background save-directory fingerprinting for AppLaunch.
        if step == Step::AppLaunch {
            self.poll_save_fingerprint(app);
            if !self.active() || self.step != Some(Step::AppLaunch) {
                return;
            }
        }

        if matches!(step, Step::StoreBrowse | Step::StoreInstall)
            && app.page() == Page::Store
            && app.redesign.drawer == Drawer::Search
            && !self.store_query_sent
        {
            if step == Step::StoreBrowse {
                if app.active_search_query().is_empty() {
                    input.text.extend("game".chars().map(TextInput::Char));
                    self.store_query_sent = true;
                    return;
                }
            } else {
                let count = app.active_search_query().chars().count();
                for _ in 0..count {
                    input.text.push(TextInput::Backspace);
                }
                self.store_query_sent = true;
                if count > 0 {
                    return;
                }
            }
            self.store_query_sent = true;
        }

        if self.manual_ready && self.manual_entered {
            self.handle_manual_frame(step, input, pad, app, dt);
            return;
        }
        app.set_compat_hud(None);

        if app.page() == Page::ButtonTest && step != Step::ManualButton {
            input.held.push(Action::B);
            return;
        }
        if self.cooldown > 0 {
            self.cooldown -= 1;
            return;
        }
        if let Some(action) = self.action_for(step, app) {
            self.log_action(
                "动作",
                &format!(
                    "action={action:?} page={} category={:?} item={:?}",
                    app.page().name(),
                    app.focused_category(),
                    app.focused_item_id(),
                ),
            );
            input.pressed.push(action);
            input.held.push(action);
            self.cooldown = 5;
        }
    }

    fn handle_cancel_frame(&mut self, input: &mut Input, app: &mut App, dt: f32) {
        self.cancel_elapsed += f64::from(dt);
        if !self.cancel_settings_restored {
            app.restore_compatibility_settings(self.original_brightness, self.original_volume);
            app.dismiss_compatibility_dialog();
            self.cancel_settings_restored = true;
        }
        if self.cancel_elapsed <= 4.0 {
            match app.page() {
                Page::ButtonTest => {
                    input.pressed.push(Action::B);
                    input.held.push(Action::B);
                    return;
                }
                Page::DisplayTest | Page::AudioTest => {
                    if self.cooldown > 0 {
                        self.cooldown -= 1;
                    } else {
                        input.pressed.push(Action::B);
                        input.held.push(Action::B);
                        self.cooldown = 2;
                    }
                    return;
                }
                _ => {}
            }
        }
        self.finish(Status::Cancelled, "由用户取消，设置已恢复");
        app.toast("已取消兼容性测试，设置已恢复");
    }

    fn handle_manual_frame(
        &mut self,
        step: Step,
        input: &mut Input,
        pad: &mut RawPad,
        app: &mut App,
        dt: f32,
    ) {
        if self.manual_leave_pending {
            app.set_compat_hud(None);
            input.pressed.push(Action::B);
            input.held.push(Action::B);
            return;
        }

        // Auto-mark hardware items that are genuinely absent on this board (e.g.
        // no rumble motor or no gamepad RGB LEDs) as `not_applicable`.
        self.advance_unavailable_manual_items(app);
        if !self.active() || self.step != Some(step) {
            return;
        }
        if self.manual_leave_pending {
            app.set_compat_hud(None);
            input.pressed.push(Action::B);
            input.held.push(Action::B);
            return;
        }

        // Capture per-item hardware baselines the first frame we sit on an item.
        self.init_manual_baselines(step, app);
        self.sync_manual_hud(app);

        // 1. Check automatic signal-driven items FIRST so pressing Start/Select/L2/B
        // when testing those buttons registers as the button signal, not a verdict or exit.
        if Self::manual_auto_advances(step, self.manual_item_index) {
            if let Some(note) = self.detect_auto_manual_signal(step, self.manual_item_index, input, pad, app, dt) {
                self.manual_signal_seen = true;
                self.manual_signal_note = Some(note.clone());
                self.log_action("人工信号", &note);
                app.toast(format!("已通过：{note}"));
                // Prevent a button press that just passed its item from leaking
                // into an unrelated page action or starting ButtonTest's hold-B exit.
                if step == Step::ManualButton {
                    consume_action(input, Action::Start);
                    consume_action(input, Action::Select);
                    consume_action(input, Action::B);
                }
                self.record_manual_verdict(app, "passed");
                if self.manual_leave_pending {
                    app.set_compat_hud(None);
                    input.pressed.push(Action::B);
                    input.held.push(Action::B);
                }
                return;
            }
        } else if Self::manual_signal_required(step, self.manual_item_index) && !self.manual_signal_seen {
            if let Some(note) = self.detect_advisory_manual_signal(step, self.manual_item_index, input, pad, app) {
                self.manual_signal_seen = true;
                self.manual_signal_note = Some(note.clone());
                self.log_action("人工信号", &note);
                let skip_key = Self::manual_verdict_skip_label(step, self.manual_item_index);
                app.toast(format!("已收到 {note}，请确认后按 Start 正常 / Select 异常 / {skip_key} 跳过"));
                self.sync_manual_hud(app);
            }
        }

        // Special interactive action: on ManualHardware sleep item (index 1), A
        // requests Sleep and is consumed so Page::Diagnostics never activates row 0.
        if step == Step::ManualHardware && self.manual_item_index == 1 && input.just_pressed(Action::A) {
            consume_action(input, Action::A);
            if app.request_compatibility_sleep() {
                app.toast("已请求进入休眠，请唤醒设备继续");
                self.log_action("人工信号", "已通过 A 键触发系统休眠请求");
            } else {
                app.toast("当前环境不支持休眠，可按 L2 跳过");
            }
        }

        // 2. Read verdict keys (and ALWAYS strip consumed verdict keys so they
        // never leak into AudioTest's Start->save_audio_test_tuning or ButtonTest!).
        let decision = self.take_manual_decision(step, input, pad);

        // Keep verdict keys and accidental page-exit keys stripped while waiting
        // for human input. Hold Start+Select cancels cleanly via handle_cancel_frame.
        match step {
            Step::ManualButton => {
                consume_action(input, Action::B);
                if !Self::manual_auto_advances(step, self.manual_item_index) {
                    // Rumble/LED items use R1 for Skip so L2/R2 analog triggers
                    // and A/Y/X remain completely free to trigger rumble and LEDs.
                    consume_action(input, Action::Start);
                    consume_action(input, Action::Select);
                    consume_action(input, Action::R);
                }
            }
            Step::ManualDisplay => {
                consume_action(input, Action::Start);
                consume_action(input, Action::Select);
                consume_action(input, Action::L2);
                consume_action(input, Action::B);
            }
            Step::ManualAudio => {
                consume_action(input, Action::Start);
                consume_action(input, Action::Select);
                consume_action(input, Action::L2);
                // Allow B to stop active tone playback, but never pop Page::AudioTest.
                if !app.audio_test.playing {
                    consume_action(input, Action::B);
                }
            }
            Step::ManualHardware => {
                consume_action(input, Action::Start);
                consume_action(input, Action::Select);
                consume_action(input, Action::L2);
                consume_action(input, Action::A);
                consume_action(input, Action::B);
                consume_action(input, Action::X);
                consume_action(input, Action::Y);
            }
            _ => {}
        }

        if let Some(decision) = decision {
            self.record_manual_verdict(app, decision);
            if self.manual_leave_pending {
                app.set_compat_hud(None);
                input.pressed.push(Action::B);
                input.held.push(Action::B);
            }
        }
    }

    fn take_manual_decision(
        &mut self,
        step: Step,
        input: &mut Input,
        pad: &mut RawPad,
    ) -> Option<&'static str> {
        if let Some(cli_decision) = self.manual_decision.take() {
            return Some(cli_decision);
        }
        if step == Step::ManualButton {
            if Self::manual_auto_advances(step, self.manual_item_index) {
                // For button-signal items, allow Select/L2 (or R2 when testing Select/L2)
                // to mark broken or absent buttons failed/skipped without colliding with
                // the button currently under test.
                let (fail_key, skip_key) = match self.manual_item_index {
                    10 => (Action::Select, Action::R2), // testing L2
                    13 => (Action::R2, Action::L2),     // testing Select
                    _ => (Action::Select, Action::L2),
                };
                if input.just_pressed(fail_key) {
                    consume_action(input, fail_key);
                    if fail_key == Action::R2 {
                        pad.axes[5] = 0.0;
                    }
                    return Some("failed");
                }
                if input.just_pressed(skip_key) {
                    consume_action(input, skip_key);
                    if skip_key == Action::L2 {
                        pad.axes[4] = 0.0;
                    } else if skip_key == Action::R2 {
                        pad.axes[5] = 0.0;
                    }
                    return Some("skipped");
                }
                return None;
            }
            // For rumble (16) and LED (17) checks on Page::ButtonTest, bind Skip
            // to R1 instead of L2 so pulling L2/R2 tests analog trigger rumble.
            if input.just_pressed(Action::Start) {
                consume_action(input, Action::Start);
                return Some("passed");
            } else if input.just_pressed(Action::Select) {
                consume_action(input, Action::Select);
                return Some("failed");
            } else if input.just_pressed(Action::R) {
                consume_action(input, Action::R);
                return Some("skipped");
            }
            return None;
        }
        if input.just_pressed(Action::Start) {
            consume_action(input, Action::Start);
            Some("passed")
        } else if input.just_pressed(Action::Select) {
            consume_action(input, Action::Select);
            Some("failed")
        } else if input.just_pressed(Action::L2) {
            consume_action(input, Action::L2);
            pad.axes[4] = 0.0;
            Some("skipped")
        } else {
            None
        }
    }

    fn init_manual_baselines(&mut self, step: Step, app: &App) {
        match step {
            Step::ManualAudio if self.manual_item_index == 1 && self.manual_audio_baseline.is_none() => {
                let (jack, transitions) = app
                    .audio_test
                    .report
                    .as_ref()
                    .map_or((None, 0), |r| (r.jack_inserted, r.jack_transitions));
                let route = app.snapshot.as_ref().and_then(|s| s.local_audio);
                self.manual_audio_baseline = Some((jack, transitions, route));
            }
            Step::ManualHardware => match self.manual_item_index {
                0 if self.manual_hw_charging_baseline.is_none() => {
                    self.manual_hw_charging_baseline = Some(current_charging(app));
                }
                1 if self.manual_hw_suspend_baseline.is_none() => {
                    self.manual_hw_suspend_baseline =
                        Some(read_suspend_success(&self.suspend_stats_path));
                    self.manual_hw_suspend_offset = Some(kernel_suspend_offset_secs());
                    self.manual_hw_poll_accum = 0.0;
                }
                _ => {}
            },
            _ => {}
        }
    }

    fn detect_auto_manual_signal(
        &mut self,
        step: Step,
        index: usize,
        input: &Input,
        pad: &RawPad,
        app: &App,
        dt: f32,
    ) -> Option<String> {
        match step {
            Step::ManualButton => {
                let label = Self::manual_item_label(step, index)?;
                let stick_centered = pad.axes[0].abs() < 0.25 && pad.axes[1].abs() < 0.25;
                let matched = match index {
                    0 => pad.down(Button::Up) || (stick_centered && input.just_pressed(Action::Up)),
                    1 => pad.down(Button::Down) || (stick_centered && input.just_pressed(Action::Down)),
                    2 => pad.down(Button::Left) || (stick_centered && input.just_pressed(Action::Left)),
                    3 => pad.down(Button::Right) || (stick_centered && input.just_pressed(Action::Right)),
                    4 => input.just_pressed(Action::A) || pad.down(Button::A),
                    5 => input.just_pressed(Action::B) || pad.down(Button::B),
                    6 => input.just_pressed(Action::X) || pad.down(Button::X),
                    7 => input.just_pressed(Action::Y) || pad.down(Button::Y),
                    8 => input.just_pressed(Action::L) || pad.down(Button::L1),
                    9 => input.just_pressed(Action::R) || pad.down(Button::R1),
                    10 => input.just_pressed(Action::L2) || pad.down(Button::L2) || pad.axes[4] > 0.5,
                    11 => input.just_pressed(Action::R2) || pad.down(Button::R2) || pad.axes[5] > 0.5,
                    12 => input.just_pressed(Action::Start) || pad.down(Button::Start),
                    13 => input.just_pressed(Action::Select) || pad.down(Button::Select),
                    14 => pad.axes[0].abs() > 0.55 || pad.axes[1].abs() > 0.55,
                    15 => pad.axes[2].abs() > 0.55 || pad.axes[3].abs() > 0.55,
                    _ => false,
                };
                matched.then(|| label.to_owned())
            }
            Step::ManualHardware => match index {
                0 => {
                    let before = self.manual_hw_charging_baseline.flatten();
                    let now = current_charging(app);
                    match (before, now) {
                        (Some(b), Some(n)) if b != n => {
                            Some(format!("充电状态变化 (charging {b} → {n})"))
                        }
                        _ => None,
                    }
                }
                1 => {
                    self.manual_hw_poll_accum += f64::from(dt);
                    if self.manual_hw_poll_accum >= 0.5 {
                        self.manual_hw_poll_accum = 0.0;
                        let before = self.manual_hw_suspend_baseline.flatten();
                        let now = read_suspend_success(&self.suspend_stats_path);
                        if let (Some(b), Some(n)) = (before, now) {
                            if n > b {
                                return Some(format!("休眠唤醒 (suspend_stats.success {b} → {n})"));
                            }
                        }
                        if let (Some(base_off), Some(cur_off)) = (
                            self.manual_hw_suspend_offset.flatten(),
                            kernel_suspend_offset_secs(),
                        ) {
                            if cur_off - base_off >= 1.0 {
                                return Some(format!(
                                    "休眠唤醒 (boottime suspend +{:.1}s)",
                                    cur_off - base_off
                                ));
                            }
                        }
                    }
                    None
                }
                _ => None,
            },
            _ => None,
        }
    }

    fn detect_advisory_manual_signal(
        &self,
        step: Step,
        index: usize,
        input: &Input,
        pad: &RawPad,
        app: &App,
    ) -> Option<String> {
        match step {
            Step::ManualButton if index == 16 => {
                let triggered = input.pressed(Action::A)
                    || input.pressed(Action::Y)
                    || input.pressed(Action::L2)
                    || input.pressed(Action::R2)
                    || pad.down(Button::L2)
                    || pad.down(Button::R2)
                    || pad.axes[4] > 0.3
                    || pad.axes[5] > 0.3;
                triggered.then(|| "震动触发操作".into())
            }
            Step::ManualButton if index == 17 => {
                input.pressed(Action::X).then(|| "灯光模式切换".into())
            }
            Step::ManualDisplay => {
                (input.pressed(Action::A) || input.pressed(Action::Left) || input.pressed(Action::Right))
                    .then(|| "屏幕色彩与亮度切换".into())
            }
            Step::ManualAudio if index == 0 => input.pressed(Action::A).then(|| "扬声器测试音播放".into()),
            Step::ManualAudio if index == 1 => {
                let (base_jack, base_tx, base_route) = self.manual_audio_baseline?;
                let (cur_jack, cur_tx) = app
                    .audio_test
                    .report
                    .as_ref()
                    .map_or((None, 0), |r| (r.jack_inserted, r.jack_transitions));
                let cur_route = app.snapshot.as_ref().and_then(|s| s.local_audio);
                let jack_changed = cur_tx > base_tx
                    || matches!((base_jack, cur_jack), (Some(a), Some(b)) if a != b);
                let route_changed = matches!((base_route, cur_route), (Some(a), Some(b)) if a != b);
                (jack_changed || route_changed).then(|| "耳机插拔和线路切换".into())
            }
            _ => None,
        }
    }

    pub fn observe_frame(&mut self, sample: FrameSample) {
        if !self.active() {
            return;
        }
        self.performance.observe(sample);
    }

    pub fn after_frame(&mut self, app: &mut App) {
        if !self.active() {
            return;
        }
        if self.cancel_requested {
            return;
        }
        let Some(step) = self.step else {
            return;
        };
        match step {
            Step::Home if app.page() == Page::Home => {
                self.complete_step("页面与当前焦点已回到我的口袋")
            }
            Step::HomeBrowse if app.page() == Page::Home => match self.browse_phase {
                0 if app.redesign.drawer == Drawer::HomeNav => self.browse_phase = 1,
                1 if app.redesign.drawer == Drawer::None
                    && app.redesign.home_view == HomeView::List =>
                {
                    self.browse_phase = 3
                }
                2 if app.redesign.drawer == Drawer::None
                    && app.redesign.home_view == HomeView::List =>
                {
                    self.browse_phase = 3
                }
                3 if matches!(app.redesign.drawer, Drawer::HomeFilter | Drawer::Search) => {
                    self.browse_phase = 4
                }
                4 if app.redesign.drawer == Drawer::None => self.browse_phase = 5,
                5 => self.complete_step("切换视图、打开筛选并返回，页面仍为我的口袋"),
                _ => {}
            },
            Step::Settings if app.page() == Page::Settings => {
                self.complete_step("设置模块已打开并可继续操作")
            }
            Step::SettingsCategories
                if app.page() == Page::Settings
                    && !app.settings_in_content()
                    && self.category_returning =>
            {
                let category = Category::ALL[self.category_index];
                let item_count = app
                    .settings_items(category)
                    .iter()
                    .filter(|item| item.focusable())
                    .count();
                self.log_action(
                    "分类完成",
                    &format!("{} items={item_count} moved={}", category.key(), self.category_moved),
                );
                self.category_returning = false;
                self.category_entered = false;
                self.category_moved = false;
                if self.category_index + 1 == Category::ALL.len() {
                    self.complete_step("21 个设置分类逐一进入、移动焦点并返回");
                } else {
                    self.category_index += 1;
                    self.cooldown = 5;
                }
            }
            Step::DisplayOpen if !app.settings_has_item(Category::Display, ItemId::Brightness) => {
                self.complete_step_status("not_applicable", "该机型没有可用背光控制");
            }
            Step::DisplayOpen
                if self.in_category(app, Category::Display, Some(ItemId::Brightness)) =>
            {
                self.capture_original(app, true);
                self.complete_step("显示页和亮度行已聚焦");
            }
            Step::BrightnessDown
                if !app.settings_has_item(Category::Display, ItemId::Brightness) =>
            {
                self.complete_step_status("not_applicable", "该机型没有可用背光控制");
            }
            Step::BrightnessDown if self.slider_less_than(app, true) || self.slider_at_min(app) => {
                self.complete_step(if self.slider_at_min(app) {
                    "亮度已经在最低值"
                } else {
                    "亮度已改变并由页面读回"
                })
            }
            Step::DisplayBack
                if app.page() == Page::Settings
                    && !app.settings_in_content()
                    && app.focused_category() == Category::Display =>
            {
                self.complete_step("返回设置侧栏");
            }
            Step::DisplayReenter
                if self.in_category(app, Category::Display, Some(ItemId::Brightness)) =>
            {
                self.complete_step("重新进入显示并核对亮度");
            }
            Step::BrightnessRestore
                if !app.settings_has_item(Category::Display, ItemId::Brightness) =>
            {
                self.complete_step_status("not_applicable", "该机型没有可用背光控制");
            }
            Step::BrightnessRestore if self.slider_matches(app, true) => {
                self.complete_step("亮度已恢复到可达的原始设置值")
            }
            Step::SoundOpen if !app.settings_has_item(Category::Sound, ItemId::Volume) => {
                self.complete_step_status("not_applicable", "该机型没有可用音量控制");
            }
            Step::SoundOpen if self.in_category(app, Category::Sound, Some(ItemId::Volume)) => {
                self.capture_original(app, false);
                self.complete_step("声音页和音量行已聚焦");
            }
            Step::VolumeDown if !app.settings_has_item(Category::Sound, ItemId::Volume) => {
                self.complete_step_status("not_applicable", "该机型没有可用音量控制");
            }
            Step::VolumeDown if self.slider_less_than(app, false) || self.slider_at_min(app) => {
                self.complete_step(if self.slider_at_min(app) {
                    "音量已经静音"
                } else {
                    "音量已改变并由页面读回"
                })
            }
            Step::VolumeRestore if !app.settings_has_item(Category::Sound, ItemId::Volume) => {
                self.complete_step_status("not_applicable", "该机型没有可用音量控制");
            }
            Step::VolumeRestore if self.slider_matches(app, false) => {
                self.complete_step("音量已恢复到可达的原始设置值")
            }
            Step::BatteryOpen if self.in_category(app, Category::Battery, None) => {
                self.complete_step("电池页已打开")
            }
            Step::RuntimeOpen if self.in_category(app, Category::Runtimes, None) => {
                self.complete_step("运行时页已打开")
            }
            Step::StoreVisit if app.page() == Page::Store => self.complete_step("商店页已打开"),
            Step::StoreBrowse if app.page() == Page::Store => match self.browse_phase {
                0 if app.redesign.drawer == Drawer::StoreNav => self.browse_phase = 1,
                1 if app.redesign.drawer == Drawer::Search => self.browse_phase = 2,
                2 if app.redesign.drawer == Drawer::None => self.browse_phase = 3,
                3 => self.complete_step("输入商店搜索词并返回，页面仍可继续浏览"),
                _ => {}
            },
            Step::StoreInstall => self.after_store_install_frame(app),
            Step::AppLaunch => self.after_app_launch_frame(app),
            Step::DiagnosticsOpen if app.page() == Page::Diagnostics => {
                let simulated = app
                    .snapshot
                    .as_ref()
                    .is_some_and(|snapshot| snapshot.simulated);
                if !self.diagnostics_waiting {
                    // Wait for any prior ViewReport collect/save worker to finish
                    // so we neither reuse a stale report nor race its GIZLETBOOT write.
                    if app.diagnostics.busy() {
                        return;
                    }
                    // Do not reuse a report from a previous compatibility run.
                    app.diagnostics.report = None;
                    app.diagnostics.request_report_only(&self.prefix, simulated);
                    self.log_action("系统探针", "已请求本轮硬件、休眠、CPU/GPU、存储与视频诊断报告");
                    self.diagnostics_waiting = true;
                }
                if let Some(report) = app.diagnostics.report.as_ref() {
                    if !report.connectivity.failed_units.is_empty() {
                        let failed = report.connectivity.failed_units.join(", ");
                        self.fail_current(
                            &format!("检测到失败系统服务：{failed}"),
                            "无失败系统服务",
                            &failed,
                        );
                        return;
                    }
                    let mut missing = Vec::new();
                    if report.compute.cpufreq.is_empty() && report.compute.devfreq.is_empty() {
                        missing.push("CPU/GPU");
                    }
                    if report.storage.blocks.is_empty() && report.storage.mounts.is_empty() {
                        missing.push("存储");
                    }
                    if report.connectivity.net_interfaces.is_empty()
                        && report.connectivity.ip_addrs.is_empty()
                    {
                        missing.push("网络");
                    }
                    if report.peripherals.audio_cards.is_empty() {
                        missing.push("音频");
                    }
                    if report.display.drm_connectors.is_empty() {
                        missing.push("视频");
                    }
                    let detail = if missing.is_empty() {
                        "系统服务正常，硬件、CPU/GPU、存储、网络、音视频探针均有记录".into()
                    } else {
                        format!("系统服务正常，但探针未提供：{}", missing.join("、"))
                    };
                    let status = if missing.is_empty() { "passed" } else { "untested" };
                    self.complete_step_status(status, &detail);
                } else if self.step_elapsed > 15.0 && !app.diagnostics.busy() {
                    self.complete_step_status("untested", "系统探针未在 15 秒内返回报告");
                }
            }
            Step::ManualButton | Step::ManualDisplay | Step::ManualAudio | Step::ManualHardware => {
                let page = match step {
                    Step::ManualButton => Page::ButtonTest,
                    Step::ManualDisplay => Page::DisplayTest,
                    Step::ManualAudio => Page::AudioTest,
                    Step::ManualHardware => Page::Diagnostics,
                    _ => unreachable!(),
                };
                if app.page() == page {
                    self.manual_entered = true;
                    self.manual_ready = true;
                    if step == Step::ManualDisplay && self.original_brightness.is_none() {
                        if let Some(value) = app
                            .snapshot
                            .as_ref()
                            .and_then(|snapshot| snapshot.brightness.as_ref().ok().copied())
                        {
                            self.original_brightness = Some(value);
                            if let Some(state) = self.state.as_mut() {
                                state.original_brightness = Some(format!("{value:.3}"));
                                let _ = compatibility::save(&self.prefix, state);
                            }
                        }
                    }
                    self.advance_unavailable_manual_items(app);
                    if !self.manual_leave_pending && self.step == Some(step) {
                        self.prompt_manual_item(app);
                        self.sync_manual_hud(app);
                    }
                    return;
                }
                if self.manual_entered {
                    let (status, base_verdict) = match self.manual_decision {
                        Some("passed") => ("passed", "人工子项均通过"),
                        Some("failed") => ("failed", "人工子项存在异常"),
                        Some("skipped") => ("skipped", "人工子项存在跳过"),
                        Some("not_applicable") => ("not_applicable", "当前设备无对应硬件"),
                        _ => ("failed", "离开测试页前未完成人工子项判定"),
                    };
                    let verdict = if self.manual_na_labels.is_empty() || status == "not_applicable" {
                        base_verdict.to_owned()
                    } else {
                        format!(
                            "{base_verdict}（无硬件项不适用：{}）",
                            self.manual_na_labels.join("、")
                        )
                    };
                    app.set_compat_hud(None);
                    app.restore_compatibility_settings(self.original_brightness, self.original_volume);
                    self.complete_step_status(status, &verdict);
                }
            }
            _ => {}
        }
    }

    fn after_store_install_frame(&mut self, app: &mut App) {
        if self.store_phase == 0 && app.redesign.drawer == Drawer::StoreNav {
            self.store_phase = 1;
        } else if self.store_phase == 1 && app.redesign.drawer == Drawer::Search {
            self.store_phase = 2;
        } else if self.store_phase == 2
            && app.redesign.drawer == Drawer::None
            && self.store_query_sent
            && app.active_search_query().is_empty()
        {
            self.store_phase = 3;
        } else if self.store_phase == 4 && app.page() == Page::StoreDetail {
            if let Some(target) = self.store_target.as_ref() {
                if self.target_job_active(app, target) {
                    self.store_phase = 5;
                    self.store_job_missing_secs = 0.0;
                    self.log_milestone("商店安装", &format!("已提交 {} 的下载和安装任务", target.name));
                } else if app.installed_kind(&target.id).is_some() {
                    self.record_store_install_success(app, target.id.clone());
                } else if let Some(err) = app.take_store_last_error() {
                    self.handle_store_install_error(&err);
                }
            }
        } else if self.store_phase == 5 {
            if let Some(target) = self.store_target.clone() {
                if self.target_job_active(app, &target) {
                    self.store_job_missing_secs = 0.0;
                } else if app.installed_kind(&target.id).is_some() {
                    self.record_store_install_success(app, target.id);
                } else if let Some(err) = app.take_store_last_error() {
                    self.handle_store_install_error(&err);
                } else {
                    self.store_job_missing_secs += f64::from(self.last_dt);
                    if self.store_job_missing_secs >= STORE_JOB_MISSING_GRACE_SECS {
                        self.fail_current(
                            &format!("商店安装任务中断且未安装 {}", target.name),
                            "下载并安装完成",
                            "任务消失且应用未安装",
                        );
                    }
                }
            }
        } else if self.store_phase == 6 && app.page() == Page::Store {
            if self.store_installed.len() >= 2 {
                self.complete_step("已通过商店真实下载并安装两款游戏，覆盖可用运行路径");
                return;
            }
            self.store_target = None;
            self.store_job_missing_secs = 0.0;
            if app.in_store_all_list() && app.active_search_query().is_empty() {
                self.store_phase = 3;
            } else {
                self.store_phase = 0;
                self.store_query_sent = false;
            }
        }
    }

    fn record_store_install_success(&mut self, app: &App, id: String) {
        let playable = app.package_playability_tier(&id) == 0;
        let (runner_ref, runtime_deps) = app
            .installed_package(&id)
            .map(|pkg| {
                (
                    pkg.manifest.runner.as_deref().unwrap_or("native").to_owned(),
                    pkg.manifest.runtimes.join(","),
                )
            })
            .unwrap_or_else(|| ("native".into(), String::new()));
        self.store_installed.push(id.clone());
        if let Some(state) = self.state.as_mut() {
            if !state.installed_this_run.iter().any(|existing| existing == &id) {
                state.installed_this_run.push(id.clone());
                let _ = compatibility::save(&self.prefix, state);
            }
        }
        self.log_milestone(
            "商店安装",
            &format!("安装完成 id={id} runner={runner_ref} runtimes=[{runtime_deps}] playability={playable}"),
        );
        self.store_phase = 6;
    }

    fn handle_store_install_error(&mut self, err: &str) {
        let lower = err.to_ascii_lowercase();
        if lower.contains("offline") || lower.contains("network") {
            self.complete_step_status("untested", &format!("网络不可用，商店安装未测：{err}"));
        } else {
            self.fail_current(&format!("商店安装失败：{err}"), "下载并安装完成", err);
        }
    }

    fn after_app_launch_frame(&mut self, app: &mut App) {
        if !self.handoff_check_pending {
            if self.launch_sent {
                if let Some(title) = app.compatibility_blocking_dialog_title().map(str::to_owned) {
                    app.dismiss_compatibility_dialog();
                    self.launch_sent = false;
                    self.launch_sent_elapsed = 0.0;
                    let summary = title.lines().next().unwrap_or(&title).trim();
                    self.fail_current(
                        &format!("应用启动被弹窗阻塞：{summary}"),
                        "应用进入启动流程并 handoff",
                        summary,
                    );
                    return;
                }
                if !app.is_launching() {
                    self.launch_sent_elapsed += f64::from(self.last_dt);
                    if self.launch_sent_elapsed > 3.0 {
                        self.launch_sent = false;
                        self.launch_sent_elapsed = 0.0;
                        self.fail_current(
                            "已触发应用启动，但 Launcher 未进入启动流程",
                            "Launcher 进入启动流程并 handoff",
                            app.page().name(),
                        );
                    }
                } else {
                    self.launch_sent_elapsed = 0.0;
                }
            }
            return;
        }
        let (expected, exit_code, auto_ended) = match self.state.as_ref() {
            Some(state) => (
                state.expected_app.clone(),
                state.handoff_exit_code,
                state.handoff_auto_ended,
            ),
            None => return,
        };
        if !auto_ended && exit_code.is_some_and(|code| code != 0) {
            self.handoff_check_pending = false;
            self.fail_current(
                &format!("应用启动后异常退出 (exit={})", exit_code.unwrap_or(-1)),
                "应用正常运行并干净返回",
                &format!("exit_code={}", exit_code.unwrap_or(-1)),
            );
            return;
        }
        if app.page() == Page::Home {
            if self.save_fp_kind == SaveFpKind::None {
                if let Some(id) = expected {
                    self.save_fp_rx = Some(spawn_save_fingerprint(self.prefix.clone(), id));
                    self.save_fp_kind = SaveFpKind::AfterReturn;
                } else {
                    self.handoff_check_pending = false;
                    self.fail_current("缺少预期应用 ID", "原应用焦点", "无预期应用");
                }
            }
        } else if self.step_elapsed > 5.0 {
            self.handoff_check_pending = false;
            self.fail_current(
                "应用返回后未回到 Home",
                "Launcher Home",
                app.page().name(),
            );
        }
    }

    fn poll_save_fingerprint(&mut self, app: &mut App) {
        let Some(rx) = self.save_fp_rx.as_ref() else {
            return;
        };
        let fp = match rx.try_recv() {
            Ok(fp) => fp,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => None,
        };
        self.save_fp_rx = None;
        let kind = std::mem::replace(&mut self.save_fp_kind, SaveFpKind::None);
        match kind {
            SaveFpKind::BeforeLaunch => {
                if let Some(state) = self.state.as_mut() {
                    state.save_before = fp;
                    let _ = compatibility::save(&self.prefix, state);
                }
                self.boot_sync.flush();
                self.launch_ready = true;
            }
            SaveFpKind::AfterReturn => {
                self.handoff_check_pending = false;
                self.recovery_elapsed = 0.0;
                let (expected, save_before, pass) = match self.state.as_ref() {
                    Some(state) => (
                        state.expected_app.clone(),
                        state.save_before.clone(),
                        state.handoff_pass,
                    ),
                    None => return,
                };
                let save_changed = match (save_before.as_deref(), fp.as_deref()) {
                    (Some(before), Some(after)) => before != after,
                    (None, Some(_)) => true,
                    _ => false,
                };
                if let Some(state) = self.state.as_mut() {
                    state.save_after = fp.clone();
                }
                let focused = app.compatibility_home_focused_id();
                if focused.as_deref() != expected.as_deref() {
                    self.fail_current(
                        "应用返回后 Home 焦点未恢复",
                        expected.as_deref().unwrap_or("原应用焦点"),
                        focused.as_deref().unwrap_or("无焦点应用"),
                    );
                    return;
                }
                if save_changed && pass == 0 {
                    if let Some(state) = self.state.as_mut() {
                        state.handoff_pass = 1;
                        state.handoff_returned = false;
                        state.handoff_exit_code = None;
                        state.handoff_auto_ended = false;
                        state.save_before = fp;
                        let _ = compatibility::save(&self.prefix, state);
                    }
                    self.launch_ready = true;
                    self.launch_sent = false;
                    self.log_milestone("应用读档", "首次运行检测到存档变更，准备二次启动验证读档");
                    self.boot_sync.flush();
                    return;
                }
                if let Some(state) = self.state.as_mut() {
                    state.handoff_returned = false;
                    state.expected_app = None;
                    state.handoff_exit_code = None;
                    state.handoff_auto_ended = false;
                    state.handoff_pass = 0;
                }
                let detail = if pass > 0 {
                    "应用启动、存档变更、二次启动读档与 Home 焦点恢复通过"
                } else {
                    "应用启动与返回 Home 焦点恢复通过（自动待机窗口内未产生存档变更）"
                };
                self.complete_step(detail);
            }
            SaveFpKind::None => {}
        }
    }

    fn settings_category_action(&mut self, app: &App) -> Option<Action> {
        if app.page() != Page::Settings {
            return self.ensure_settings_action(app);
        }
        let target = Category::ALL[self.category_index];
        if !app.categories().contains(&target) {
            self.log_action("分类跳过", &format!("{}：当前模式不可见", target.key()));
            if self.category_index + 1 == Category::ALL.len() {
                self.complete_step_status("not_applicable", "当前模式没有全部 21 个设置分类");
            } else {
                self.category_index += 1;
                self.category_entered = false;
                self.category_moved = false;
                self.category_returning = false;
            }
            return None;
        }
        if !app.settings_in_content() {
            if app.focused_category() != target {
                let categories = app.categories();
                let current = categories
                    .iter()
                    .position(|c| *c == app.focused_category())
                    .unwrap_or(0);
                let wanted = categories
                    .iter()
                    .position(|c| *c == target)
                    .unwrap_or(current);
                return Some(if current < wanted {
                    Action::Down
                } else {
                    Action::Up
                });
            }
            if !self.category_entered {
                self.category_entered = true;
                return Some(Action::A);
            }
            return None;
        }
        let focusable_count = app
            .settings_items(target)
            .iter()
            .filter(|item| item.focusable())
            .count();
        if !self.category_moved && focusable_count > 1 {
            self.category_moved = true;
            return Some(Action::Down);
        }
        if !self.category_returning {
            self.category_returning = true;
            return Some(Action::B);
        }
        None
    }

    fn store_browse_action(&mut self, app: &App) -> Option<Action> {
        if app.page() != Page::Store {
            return self.open_store_action(app);
        }
        match self.browse_phase {
            0 => Some(Action::Y),
            1 if app.redesign.drawer == Drawer::StoreNav => {
                if app.redesign.store_nav_sel < crate::app::redesign::STORE_MENU_SEARCH {
                    Some(Action::Down)
                } else if app.redesign.store_nav_sel > crate::app::redesign::STORE_MENU_SEARCH {
                    Some(Action::Up)
                } else {
                    Some(Action::A)
                }
            }
            2 if app.redesign.drawer == Drawer::Search => {
                if self.store_query_sent && !app.active_search_query().is_empty() {
                    Some(Action::X)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    fn store_candidate(&self, app: &App) -> Option<(usize, StoreTarget)> {
        let mut best: Option<(u8, usize, StoreTarget)> = None;
        for (index, row) in app.store_all_rows().into_iter().enumerate() {
            let StoreListRow::Item { summary, .. } = row else { continue };
            if summary.kind != "app"
                || summary.category.as_deref() != Some("game")
                || app.installed_kind(&summary.id).is_some()
                || self.store_installed.iter().any(|id| id == &summary.id)
                || self.store_skipped_ids.iter().any(|id| id == &summary.id)
            {
                continue;
            }
            let native = summary.platform.as_deref() == Some("native");
            let rank = if self.store_installed.is_empty() {
                u8::from(!native)
            } else {
                u8::from(native)
            };
            let target = StoreTarget {
                id: summary.id.clone(),
                repo: summary.repo.clone(),
                name: summary.name.clone(),
            };
            if best.as_ref().is_none_or(|(old_rank, _, _)| rank < *old_rank) {
                best = Some((rank, index, target));
            }
        }
        best.map(|(_, index, target)| (index, target))
    }

    fn target_job_active(&self, app: &App, target: &StoreTarget) -> bool {
        app.store
            .job_for_id(&target.id)
            .is_some_and(|(job, _)| job.repo.eq_ignore_ascii_case(&target.repo))
    }

    fn store_install_action(&mut self, app: &mut App) -> Option<Action> {
        if self.store_installed.len() >= 2 && app.page() == Page::Store {
            self.complete_step("已通过商店真实下载并安装两款游戏，覆盖可用运行路径");
            return None;
        }
        if app.page() == Page::StoreDetail {
            if self.store_phase == 6 {
                return Some(Action::B);
            }
            let Some(target) = self.store_target.clone() else { return Some(Action::B) };
            if app.installed_kind(&target.id).is_some() && !self.target_job_active(app, &target) {
                self.record_store_install_success(app, target.id);
                return Some(Action::B);
            }
            if self.target_job_active(app, &target) {
                self.store_phase = 5;
                return None;
            }
            // Once submitted (phase 5), never re-submit on failure; let
            // after_store_install_frame catch the error or vanished job.
            if self.store_phase == 5 {
                return None;
            }
            let Some(detail) = app.store.detail.as_ref() else { return None };
            match &detail.data {
                Load::Loading => return None,
                Load::Failed(StoreError::Offline) => {
                    self.complete_step_status("untested", "设备离线，无法加载商店应用详情");
                    return None;
                }
                Load::Failed(err) => {
                    self.fail_current(
                        &format!("商店应用详情加载失败：{err}"),
                        "应用详情加载完成",
                        &err.to_string(),
                    );
                    return None;
                }
                Load::Ready(_) => {}
            }
            let offers = app.store_offers();
            let Some(install) = offers.iter().position(|offer| matches!(offer, Offer::Install(_))) else {
                self.store_skipped_ids.push(target.id);
                self.store_target = None;
                self.store_phase = 6;
                return Some(Action::B);
            };
            match detail.focus {
                DetailFocus::Actions(current) if current == install => {
                    app.clear_store_last_error();
                    Some(Action::A)
                }
                DetailFocus::Actions(current) if current < install => Some(Action::Right),
                DetailFocus::Actions(_) => Some(Action::Left),
                _ => Some(Action::Down),
            }
        } else if app.page() != Page::Store {
            self.open_store_action(app)
        } else {
            match self.store_phase {
                0 => Some(Action::Y),
                1 if app.redesign.drawer == Drawer::StoreNav => {
                    if app.redesign.store_nav_sel < crate::app::redesign::STORE_MENU_SEARCH {
                        Some(Action::Down)
                    } else if app.redesign.store_nav_sel > crate::app::redesign::STORE_MENU_SEARCH {
                        Some(Action::Up)
                    } else {
                        Some(Action::A)
                    }
                }
                2 if app.redesign.drawer == Drawer::Search => {
                    if self.store_query_sent && app.active_search_query().is_empty() {
                        Some(Action::X)
                    } else {
                        None
                    }
                }
                3 if app.redesign.drawer == Drawer::None => {
                    match app.store.browse_status() {
                        CatalogStatus::Loading => return None,
                        CatalogStatus::Failed(StoreError::Offline) => {
                            self.complete_step_status("untested", "设备离线，无法加载商店目录");
                            return None;
                        }
                        CatalogStatus::Failed(err) => {
                            self.fail_current(
                                &format!("商店目录加载失败：{err}"),
                                "商店目录加载完成",
                                &err.to_string(),
                            );
                            return None;
                        }
                        CatalogStatus::Ready { .. } => {}
                    }
                    let Some((index, target)) = self.store_candidate(app) else {
                        if !self.store_installed.is_empty() {
                            self.complete_step(
                                "已通过商店真实下载并安装 1 款游戏（商店无更多未安装游戏）",
                            );
                        } else {
                            self.complete_step_status("not_applicable", "商店没有可下载的未安装游戏");
                        }
                        return None;
                    };
                    self.store_target = Some(target);
                    let current = app.store.store_sel;
                    if current < index {
                        Some(Action::Down)
                    } else if current > index {
                        Some(Action::Up)
                    } else {
                        self.store_phase = 4;
                        app.clear_store_last_error();
                        Some(Action::A)
                    }
                }
                6 => Some(Action::B),
                _ => None,
            }
        }
    }

    fn manual_item_label(step: Step, index: usize) -> Option<&'static str> {
        match step {
            Step::ManualButton => [
                "按键 Up",
                "按键 Down",
                "按键 Left",
                "按键 Right",
                "按键 A",
                "按键 B",
                "按键 X",
                "按键 Y",
                "按键 L1",
                "按键 R1",
                "按键 L2",
                "按键 R2",
                "按键 Start",
                "按键 Select",
                "左摇杆",
                "右摇杆",
                "震动反馈",
                "摇杆灯光",
            ]
            .get(index)
            .copied(),
            Step::ManualDisplay => ["屏幕色彩、亮度和像素网格"].get(index).copied(),
            Step::ManualAudio => ["扬声器播放", "耳机插拔和线路切换"].get(index).copied(),
            Step::ManualHardware => ["连接充电线", "休眠后唤醒"].get(index).copied(),
            _ => None,
        }
    }

    fn manual_item_count(step: Step) -> usize {
        match step {
            Step::ManualButton => 18,
            Step::ManualDisplay => 1,
            Step::ManualAudio => 2,
            Step::ManualHardware => 2,
            _ => 0,
        }
    }

    /// True for items that automatically pass and advance when their real
    /// hardware/input signal is observed.
    fn manual_auto_advances(step: Step, index: usize) -> bool {
        match step {
            Step::ManualButton => index < 16,
            Step::ManualHardware => index < 2,
            _ => false,
        }
    }

    /// True for human-judged items where observing a signal logs confirmation
    /// before the person chooses normal / abnormal / skip.
    fn manual_signal_required(step: Step, index: usize) -> bool {
        match step {
            Step::ManualButton => matches!(index, 16 | 17),
            Step::ManualDisplay => true,
            Step::ManualAudio => index < 2,
            _ => false,
        }
    }

    fn manual_verdict_skip_label(step: Step, index: usize) -> &'static str {
        if step == Step::ManualButton && !Self::manual_auto_advances(step, index) {
            "R1"
        } else {
            "L2"
        }
    }

    fn manual_item_unavailable_reason(step: Step, index: usize, app: &App) -> Option<&'static str> {
        if step == Step::ManualButton && app.button_test.caps_probed {
            return match index {
                16 if !app.button_test.caps.rumble => Some("当前设备无震动马达"),
                17 if app.button_test.caps.leds.is_empty() => Some("当前设备无摇杆 RGB 灯光"),
                _ => None,
            };
        }
        None
    }

    fn build_manual_hud(&self, app: &App) -> Option<CompatManualHud> {
        let step = self.step?;
        if !step.is_manual() {
            return None;
        }
        let total = Self::manual_item_count(step);
        let label = Self::manual_item_label(step, self.manual_item_index)?;
        let header = format!(
            "{} · {}/{}",
            step.manual_short_title(),
            self.manual_item_index + 1,
            total
        );
        let (instruction, controls) =
            if step == Step::ManualButton && Self::manual_auto_advances(step, self.manual_item_index) {
                let (fail_key, skip_key) = match self.manual_item_index {
                    10 => ("Select", "R2"),
                    13 => ("R2", "L2"),
                    _ => ("Select", "L2"),
                };
                (
                    format!("请操作：{label}"),
                    format!("收到信号自动通过 · {fail_key} 异常 · {skip_key} 跳过 · 长按 Start+Select 取消"),
                )
            } else if step == Step::ManualButton {
                let base_instruction = match self.manual_item_index {
                    16 => "震动反馈：按 A / L2 / R2 触发震动（Y 切换模式）".into(),
                    17 => "摇杆灯光：按 X 切换灯光颜色与动效".into(),
                    _ => format!("人工检查：{label}"),
                };
                let instruction = if let Some(note) = self.manual_signal_note.as_deref() {
                    format!("已收到 {note}，请确认效果是否正常")
                } else {
                    base_instruction
                };
                (
                    instruction,
                    "Start 正常 · Select 异常 · R1 跳过 · 长按 Start+Select 取消".into(),
                )
            } else if step == Step::ManualHardware {
                let instruction = match self.manual_item_index {
                    0 => {
                        if current_charging(app) == Some(true) {
                            "请拔下或重新插入充电线".into()
                        } else {
                            "请连接充电线".into()
                        }
                    }
                    1 => "请按电源键或按 A 进入休眠，再唤醒设备".into(),
                    _ => format!("人工检查：{label}"),
                };
                let controls = match self.manual_item_index {
                    0 => "检测到充电变化自动通过 · Start 正常 · Select 异常 · L2 跳过 · 长按 Start+Select 取消",
                    1 => "唤醒后自动通过 · Start 正常 · Select 异常 · L2 跳过 · 长按 Start+Select 取消",
                    _ => "Start 正常 · Select 异常 · L2 跳过 · 长按 Start+Select 取消",
                };
                (instruction, controls.into())
            } else {
                let base_instruction = match (step, self.manual_item_index) {
                    (Step::ManualDisplay, _) => {
                        "按 A / 左右切测试图，上下 / L / R 调亮度，观察色彩与坏点".into()
                    }
                    (Step::ManualAudio, 0) => "扬声器：按 A 播放测试音，确认声音清晰无破音".into(),
                    (Step::ManualAudio, 1) => {
                        "耳机切换：插拔耳机并按 A 试听，确认耳机与扬声器切换正常".into()
                    }
                    _ => format!("人工检查：{label}"),
                };
                let instruction = if let Some(note) = self.manual_signal_note.as_deref() {
                    format!("已收到 {note}，请确认效果是否正常")
                } else {
                    base_instruction
                };
                let controls = if step == Step::ManualDisplay {
                    "X/Y 隐藏提示 · Start 正常 · Select 异常 · L2 跳过 · 长按 Start+Select 取消"
                } else {
                    "Start 正常 · Select 异常 · L2 跳过 · 长按 Start+Select 取消"
                };
                (instruction, controls.into())
            };
        Some(CompatManualHud {
            header,
            instruction,
            controls,
            signal_seen: self.manual_signal_seen,
        })
    }

    fn sync_manual_hud(&self, app: &mut App) {
        if self.manual_entered && self.manual_ready && !self.manual_leave_pending && !self.cancel_requested {
            app.set_compat_hud(self.build_manual_hud(app));
        } else {
            app.set_compat_hud(None);
        }
    }

    fn prompt_manual_item(&mut self, app: &mut App) {
        if self.manual_prompted {
            return;
        }
        let Some(hud) = self.build_manual_hud(app) else {
            return;
        };
        let prompt = format!("{}｜{}（{}）", hud.header, hud.instruction, hud.controls);
        app.set_compat_hud(Some(hud));
        app.toast(prompt.clone());
        self.log_action("人工提示", &prompt);
        self.manual_prompted = true;
    }

    fn advance_unavailable_manual_items(&mut self, app: &mut App) {
        let Some(step) = self.step else { return };
        if !step.is_manual() {
            return;
        }
        let total = Self::manual_item_count(step);
        while self.manual_item_index < total {
            let Some(reason) = Self::manual_item_unavailable_reason(step, self.manual_item_index, app) else {
                break;
            };
            let label = Self::manual_item_label(step, self.manual_item_index).unwrap_or("人工子项");
            self.manual_na_labels.push(label);
            self.log_action("人工子项", &format!("{label}：not_applicable（{reason}）"));
            self.manual_item_index += 1;
            self.manual_signal_seen = false;
            self.manual_signal_note = None;
            self.manual_prompted = false;
            self.reset_manual_baselines();
        }
        if self.manual_item_index >= total {
            self.finish_manual_step(step, app);
        }
    }

    fn finish_manual_step(&mut self, step: Step, app: &mut App) {
        let total = Self::manual_item_count(step);
        let final_status = if self.manual_failed {
            "failed"
        } else if self.manual_skipped {
            "skipped"
        } else if total > 0 && self.manual_na_labels.len() >= total {
            "not_applicable"
        } else {
            "passed"
        };
        app.set_compat_hud(None);
        if step == Step::ManualHardware {
            let detail = match final_status {
                "failed" => "人工子项存在异常",
                "skipped" => "人工子项存在跳过",
                "not_applicable" => "当前设备无对应硬件",
                _ => "人工子项均通过",
            };
            self.complete_step_status(final_status, detail);
        } else {
            self.manual_decision = Some(final_status);
            self.manual_leave_pending = true;
        }
    }

    fn record_manual_verdict(&mut self, app: &mut App, decision: &'static str) {
        let Some(step) = self.step else { return };
        let label = Self::manual_item_label(step, self.manual_item_index).unwrap_or("人工子项");
        if Self::manual_signal_required(step, self.manual_item_index) && !self.manual_signal_seen {
            self.log_action("人工提示", &format!("{label} 未检测到预期输入，仍记录人工判定"));
        }
        match decision {
            "failed" => self.manual_failed = true,
            "skipped" => self.manual_skipped = true,
            _ => {}
        }
        self.log_action("人工子项", &format!("{label}：{decision}"));
        self.manual_item_index += 1;
        self.manual_signal_seen = false;
        self.manual_signal_note = None;
        self.manual_prompted = false;
        self.reset_manual_baselines();
        self.advance_unavailable_manual_items(app);
        if self.step == Some(step) && !self.manual_leave_pending {
            self.prompt_manual_item(app);
        }
    }

    fn app_launch_action(&mut self, app: &mut App) -> Option<Action> {
        if self.handoff_check_pending || self.launch_sent {
            return None;
        }
        if !cfg!(feature = "gizlet-os") && !self.allow_handoff_in_desktop {
            self.complete_step_status("not_applicable", "桌面模式没有 Gizlet OS handoff 生命周期");
            return None;
        }
        if app.page() != Page::Home {
            return Some(Action::B);
        }
        if self.launch_ready {
            self.launch_ready = false;
            self.launch_sent = true;
            self.launch_sent_elapsed = 0.0;
            self.boot_sync.flush();
            return Some(Action::Start);
        }
        if self.save_fp_kind != SaveFpKind::None {
            return None;
        }
        let target_id = if let Some(existing) = self
            .launch_target
            .clone()
            .or_else(|| self.state.as_ref().and_then(|s| s.expected_app.clone()))
        {
            if app.compatibility_is_launch_ready(&existing) {
                existing
            } else {
                self.launch_target = None;
                let preferred = self
                    .state
                    .as_ref()
                    .map(|s| s.installed_this_run.clone())
                    .unwrap_or_default();
                let Some(picked) = app.compatibility_pick_launch_app(&preferred) else {
                    self.complete_step_status("not_applicable", "没有可直接启动的已安装应用");
                    return None;
                };
                self.launch_target = Some(picked.clone());
                picked
            }
        } else {
            let preferred = self
                .state
                .as_ref()
                .map(|s| s.installed_this_run.clone())
                .unwrap_or_default();
            let Some(picked) = app.compatibility_pick_launch_app(&preferred) else {
                self.complete_step_status("not_applicable", "没有可直接启动的已安装应用");
                return None;
            };
            self.launch_target = Some(picked.clone());
            picked
        };
        if let Some(step_action) = app.compatibility_home_focus_step(&target_id) {
            return Some(step_action);
        }
        if app.compatibility_home_focused_id().as_deref() != Some(target_id.as_str()) {
            // Focus helper reset a stale filter or switched view; step on the next frame.
            return None;
        }
        let Some(state) = self.state.as_mut() else {
            return None;
        };
        state.expected_app = Some(target_id.clone());
        state.save_after = None;
        state.handoff_returned = false;
        state.handoff_exit_code = None;
        state.handoff_auto_ended = false;
        state.handoff_pass = 0;
        let _ = compatibility::save(&self.prefix, state);
        self.log_milestone(
            "应用启动",
            &format!("记录应用 {target_id} 并计算存档指纹，等待 Launcher handoff"),
        );
        self.save_fp_rx = Some(spawn_save_fingerprint(self.prefix.clone(), target_id));
        self.save_fp_kind = SaveFpKind::BeforeLaunch;
        None
    }

    fn action_for(&mut self, step: Step, app: &mut App) -> Option<Action> {
        // Any blocking modal overlay (dialog, keyboard, QR, report viewer) swallows
        // page-switch actions like L/R/A; dismiss it first unless AppLaunch is
        // observing a launch-blocking dialog in after_app_launch_frame.
        let waiting_launch_result = step == Step::AppLaunch && self.launch_sent;
        if !waiting_launch_result && app.compatibility_has_blocking_overlay() {
            self.log_action("清理", "检测到阻塞弹窗/浮层，发送 B 关闭");
            return Some(Action::B);
        }
        let drawer_expected = matches!(step, Step::HomeBrowse | Step::StoreBrowse | Step::StoreInstall);
        if !drawer_expected && app.redesign.drawer != Drawer::None {
            return Some(Action::B);
        }
        match step {
            Step::Home => (app.page() != Page::Home).then_some(Action::B),
            Step::HomeBrowse => match self.browse_phase {
                0 if app.page() == Page::Home && app.redesign.drawer == Drawer::None => {
                    Some(Action::Y)
                }
                1 if app.redesign.drawer == Drawer::HomeNav => {
                    let list_pos = app
                        .home_nav_items()
                        .iter()
                        .position(|item| *item == crate::app::HomeNavItem::List)
                        .unwrap_or(0);
                    if app.redesign.home_nav_sel < list_pos {
                        Some(Action::Down)
                    } else if app.redesign.home_nav_sel > list_pos {
                        Some(Action::Up)
                    } else {
                        Some(Action::A)
                    }
                }
                2 if app.redesign.drawer == Drawer::HomeNav => Some(Action::A),
                3 if app.page() == Page::Home && app.redesign.drawer == Drawer::None => {
                    Some(Action::X)
                }
                4 if app.redesign.drawer != Drawer::None => Some(Action::B),
                _ => None,
            },
            Step::Settings => self.ensure_settings_action(app),
            Step::SettingsCategories => self.settings_category_action(app),
            Step::DisplayOpen => self.open_category_action(app, Category::Display, true),
            Step::BrightnessDown => {
                if self.in_category(app, Category::Display, Some(ItemId::Brightness)) {
                    self.slider_value(app)
                        .and_then(|value| (value > 0.001).then_some(Action::Left))
                } else {
                    self.open_category_action(app, Category::Display, true)
                }
            }
            Step::DisplayBack => app.settings_in_content().then_some(Action::B),
            Step::DisplayReenter => (!app.settings_in_content()).then_some(Action::A),
            Step::BrightnessRestore => {
                if !app.settings_has_item(Category::Display, ItemId::Brightness) {
                    None
                } else if self.in_category(app, Category::Display, Some(ItemId::Brightness)) {
                    if self.slider_matches(app, true) {
                        None
                    } else {
                        self.target_item_action(app, ItemId::Brightness, Action::Right)
                    }
                } else {
                    self.open_category_action(app, Category::Display, true)
                }
            }
            Step::SoundOpen => {
                if app.page() == Page::Settings
                    && app.settings_in_content()
                    && app.focused_category() == Category::Sound
                {
                    self.target_item_action(app, ItemId::Volume, Action::Down)
                } else {
                    self.open_category_action(app, Category::Sound, true)
                }
            }
            Step::VolumeDown => {
                if self.in_category(app, Category::Sound, Some(ItemId::Volume)) {
                    self.slider_value(app)
                        .and_then(|value| (value > 0.001).then_some(Action::Left))
                } else {
                    self.open_category_action(app, Category::Sound, true)
                }
            }
            Step::VolumeRestore => {
                if !app.settings_has_item(Category::Sound, ItemId::Volume) {
                    None
                } else if self.in_category(app, Category::Sound, Some(ItemId::Volume)) {
                    if self.slider_matches(app, false) {
                        None
                    } else {
                        self.target_item_action(app, ItemId::Volume, Action::Right)
                    }
                } else {
                    self.open_category_action(app, Category::Sound, true)
                }
            }
            Step::BatteryOpen => self.open_category_action(app, Category::Battery, true),
            Step::RuntimeOpen => self.open_category_action(app, Category::Runtimes, true),
            Step::StoreVisit => self.open_store_action(app),
            Step::StoreBrowse => self.store_browse_action(app),
            Step::StoreInstall => self.store_install_action(app),
            Step::AppLaunch => self.app_launch_action(app),
            Step::DiagnosticsOpen => self.open_diagnostics_action(app),
            Step::ManualButton | Step::ManualDisplay | Step::ManualAudio | Step::ManualHardware => {
                if step == Step::ManualHardware {
                    return if app.page() == Page::Diagnostics {
                        None
                    } else {
                        self.open_diagnostics_action(app)
                    };
                }
                let target_page = match step {
                    Step::ManualButton => Page::ButtonTest,
                    Step::ManualDisplay => Page::DisplayTest,
                    Step::ManualAudio => Page::AudioTest,
                    Step::ManualHardware => unreachable!(),
                    _ => unreachable!(),
                };
                if self.manual_entered || app.page() == target_page {
                    return None;
                }
                if app.page() != Page::Diagnostics {
                    return self.open_diagnostics_action(app);
                }
                let target = match step {
                    Step::ManualButton => {
                        DiagnosticsRow::QuickJump(DiagQuickJump::GamepadRumbleLed)
                    }
                    Step::ManualDisplay => DiagnosticsRow::QuickJump(DiagQuickJump::DisplayTest),
                    Step::ManualAudio => DiagnosticsRow::QuickJump(DiagQuickJump::AudioRk817),
                    Step::ManualHardware => unreachable!(),
                    _ => unreachable!(),
                };
                if app.diagnostics_focus_row().as_ref() == Some(&target) {
                    return Some(Action::A);
                }
                let rows = app.diagnostics.rows();
                let current = app.diagnostics.focus.min(rows.len().saturating_sub(1));
                if let Some(wanted) = rows.iter().position(|row| row == &target) {
                    return Some(if current < wanted { Action::Down } else { Action::Up });
                }
                Some(Action::Down)
            }
        }
    }

    fn open_store_action(&mut self, app: &App) -> Option<Action> {
        if app.page() == Page::Store {
            return None;
        }
        if app.page() == Page::Settings {
            if app.settings_in_content() {
                return Some(Action::B);
            }
            return Some(Action::L);
        }
        if app.page() == Page::Services {
            return Some(Action::L);
        }
        if app.page() == Page::Home || app.page() == Page::NowPlaying {
            return Some(Action::R);
        }
        Some(Action::B)
    }

    fn open_diagnostics_action(&mut self, app: &App) -> Option<Action> {
        if app.page() == Page::Diagnostics {
            return None;
        }
        if app.page() == Page::Store
            || app.page() == Page::Services
            || app.page() == Page::NowPlaying
        {
            return Some(Action::R);
        }
        if app.page() == Page::Settings {
            if app.focused_category() != Category::System {
                return self.open_category_action(app, Category::System, true);
            }
            if app.focused_item_id() == Some(ItemId::HardwareDiagnostics) {
                return Some(Action::A);
            }
            return self.target_item_action(app, ItemId::HardwareDiagnostics, Action::Down);
        }
        if app.page() == Page::Home || app.page() == Page::NowPlaying {
            return Some(Action::R);
        }
        Some(Action::B)
    }

    fn ensure_settings_action(&self, app: &App) -> Option<Action> {
        if app.page() == Page::Settings {
            return None;
        }
        match app.page() {
            Page::Diagnostics | Page::ButtonTest | Page::DisplayTest | Page::AudioTest => {
                Some(Action::B)
            }
            _ => Some(Action::R),
        }
    }

    fn open_category_action(&mut self, app: &App, target: Category, enter: bool) -> Option<Action> {
        if app.page() != Page::Settings {
            return self.ensure_settings_action(app);
        }
        if app.settings_in_content() {
            return if app.focused_category() == target {
                None
            } else {
                Some(Action::B)
            };
        }
        if app.focused_category() != target {
            let categories = app.categories();
            let current = categories
                .iter()
                .position(|c| *c == app.focused_category())
                .unwrap_or(0);
            let wanted = categories
                .iter()
                .position(|c| *c == target)
                .unwrap_or(current);
            return Some(if current < wanted {
                Action::Down
            } else {
                Action::Up
            });
        }
        enter.then_some(Action::A)
    }

    fn target_item_action(&self, app: &App, target: ItemId, delta: Action) -> Option<Action> {
        if !app.settings_in_content() {
            return Some(Action::A);
        }
        if app.focused_item_id() == Some(target.clone()) {
            return Some(delta);
        }
        app.settings_item_step_direction(target)
    }

    fn in_category(&self, app: &App, category: Category, item: Option<ItemId>) -> bool {
        app.page() == Page::Settings
            && app.settings_in_content()
            && app.focused_category() == category
            && item.is_none_or(|wanted| app.focused_item_id() == Some(wanted))
    }

    fn capture_original(&mut self, app: &App, brightness: bool) {
        let value = match app.focused_item_value() {
            Some(ItemValue::Slider(value)) => Some(value),
            _ => None,
        };
        if brightness {
            self.original_brightness = self.original_brightness.or(value);
            if let Some(value) = self.original_brightness {
                if let Some(state) = self.state.as_mut() {
                    state.original_brightness = Some(format!("{value:.3}"));
                    let _ = compatibility::save(&self.prefix, state);
                }
            }
        } else {
            self.original_volume = self.original_volume.or(value);
            if let Some(value) = self.original_volume {
                if let Some(state) = self.state.as_mut() {
                    state.original_volume = Some(format!("{value:.3}"));
                    let _ = compatibility::save(&self.prefix, state);
                }
            }
        }
    }

    fn slider_value(&self, app: &App) -> Option<f32> {
        match app.focused_item_value() {
            Some(ItemValue::Slider(value)) => Some(value),
            _ => None,
        }
    }

    fn slider_less_than(&self, app: &App, brightness: bool) -> bool {
        let original = if brightness {
            self.original_brightness
        } else {
            self.original_volume
        };
        self.slider_value(app)
            .zip(original)
            .is_some_and(|(now, old)| now + 0.001 < old)
    }

    fn slider_at_min(&self, app: &App) -> bool {
        self.slider_value(app).is_some_and(|value| value <= 0.001)
    }

    fn slider_matches(&self, app: &App, brightness: bool) -> bool {
        let original = if brightness {
            self.original_brightness
        } else {
            self.original_volume
        };
        self.slider_value(app)
            .zip(original)
            .is_some_and(|(now, old)| (now - old).abs() <= 0.026)
    }

    fn complete_step(&mut self, detail: &str) {
        self.complete_step_status("passed", detail);
    }

    fn fail_current(&mut self, detail: &str, expected: &str, actual: &str) {
        self.complete_step_status_with_actual("failed", detail, expected, actual);
    }

    fn complete_step_status(&mut self, status: &str, detail: &str) {
        self.complete_step_status_with_actual(status, detail, "页面、焦点和预期动作完成", detail);
    }

    fn complete_step_status_with_actual(
        &mut self,
        status: &str,
        detail: &str,
        expected: &str,
        actual: &str,
    ) {
        let performance = self.performance.summary();
        let Some(state) = self.state.as_mut() else {
            return;
        };
        let step_opt = self.step.take();
        let step_name = step_opt
            .map(|s| s.name().to_owned())
            .unwrap_or_else(|| "unknown".into());
        let phase = step_opt
            .map(Step::phase_label)
            .unwrap_or(match state.mode {
                Mode::Manual => "manual",
                Mode::Auto => "auto",
            });
        let now = compatibility::timestamp();
        state.steps.push(StepResult {
            name: step_name.clone(),
            phase: phase.into(),
            status: status.into(),
            detail: format!("{detail}; 性能：{performance}"),
            started_at: state.updated_at.clone(),
            ended_at: Some(now),
            duration_ms: (self.step_elapsed.max(0.0) * 1000.0).round() as u64,
            expected: expected.into(),
            actual: actual.into(),
        });
        state.step_index += 1;
        state.current_step = None;
        state.expected_app = None;
        state.handoff_returned = false;
        state.handoff_exit_code = None;
        state.handoff_auto_ended = false;
        state.handoff_pass = 0;
        let _ = compatibility::save(&self.prefix, state);
        self.log_milestone(
            "完成",
            &format!("{step_name}：{detail}；状态={status}；性能：{performance}"),
        );
        self.cooldown = 8;
        self.step_elapsed = 0.0;
        self.cancelled_step = None;
    }

    pub fn interrupt_and_restore(&mut self, app: &mut App, detail: &str) {
        app.set_compat_hud(None);
        if !self.active() {
            self.boot_sync.flush();
            return;
        }
        app.restore_compatibility_settings(self.original_brightness, self.original_volume);
        self.cleanup_installed();
        let step = self
            .step
            .take()
            .map(|s| s.name().to_owned())
            .or_else(|| self.state.as_ref().and_then(|s| s.current_step.clone()))
            .unwrap_or_else(|| "未开始的步骤".into());
        if let Some(state) = self.state.as_mut() {
            state.steps.push(StepResult {
                name: step.clone(),
                phase: "recovery".into(),
                status: "interrupted".into(),
                detail: detail.into(),
                started_at: state.updated_at.clone(),
                ended_at: Some(compatibility::timestamp()),
                duration_ms: (self.step_elapsed.max(0.0) * 1000.0).round() as u64,
                expected: "退出前恢复亮度和音量并写入结束记录".into(),
                actual: detail.into(),
            });
            state.status = Status::Interrupted;
            state.current_step = None;
            state.expected_app = None;
            state.handoff_returned = false;
            state.handoff_exit_code = None;
            state.handoff_auto_ended = false;
            state.handoff_pass = 0;
            let _ = compatibility::save(&self.prefix, state);
        }
        self.log_milestone("中断", &format!("{step}：{detail}"));
        self.boot_sync.flush();
        self.cancel_requested = false;
        self.cancel_hold_secs = 0.0;
    }

    fn cleanup_installed(&mut self) {
        let ids = self
            .state
            .as_ref()
            .map(|state| state.installed_this_run.clone())
            .unwrap_or_default();
        if ids.is_empty() {
            return;
        }
        let library = Library::new(self.prefix.clone());
        let store = Store::new(&library);
        let mut outcomes = Vec::new();
        let mut remaining = Vec::new();
        for id in ids {
            match store.uninstall(&library, &id) {
                Ok(_) => outcomes.push(format!("{id}=removed")),
                Err(error) => {
                    remaining.push(id.clone());
                    outcomes.push(format!(
                        "{id}=cleanup_failed:{}",
                        compatibility::redacted_detail(&error.to_string())
                    ));
                }
            }
        }
        if let Some(state) = self.state.as_mut() {
            state.installed_this_run = remaining;
            let _ = compatibility::save(&self.prefix, state);
        }
        self.log_action("清理本轮新增内容", &outcomes.join(" "));
    }

    fn finish(&mut self, status: Status, detail: &str) {
        self.cleanup_installed();
        let cancelled_step = self.cancelled_step.take();
        let Some(state) = self.state.as_mut() else {
            self.boot_sync.flush();
            return;
        };
        if let Some((step, phase)) = cancelled_step {
            let cancel_detail = if phase == "manual" {
                "用户取消，未将人工页面离开视为通过"
            } else {
                "用户取消自动步骤，已恢复可逆设置"
            };
            let cancel_expected = if phase == "manual" {
                "人工明确选择正常、异常或跳过"
            } else {
                "自动步骤完成并还原可逆设置"
            };
            state.steps.push(StepResult {
                name: step,
                phase: phase.into(),
                status: "cancelled".into(),
                detail: cancel_detail.into(),
                started_at: state.updated_at.clone(),
                ended_at: Some(compatibility::timestamp()),
                duration_ms: (self.step_elapsed.max(0.0) * 1000.0).round() as u64,
                expected: cancel_expected.into(),
                actual: "收到取消请求".into(),
            });
        }
        let failed = state
            .steps
            .iter()
            .filter(|step| step.status == "failed")
            .count();
        let skipped = state
            .steps
            .iter()
            .filter(|step| {
                matches!(
                    step.status.as_str(),
                    "skipped" | "not_applicable" | "untested"
                )
            })
            .count();
        let final_status = if status == Status::Completed
            && state
                .steps
                .iter()
                .any(|step| matches!(step.status.as_str(), "failed" | "interrupted"))
        {
            Status::CompletedWithFailures
        } else {
            status
        };
        state.status = final_status;
        state.current_step = None;
        state.expected_app = None;
        state.handoff_returned = false;
        state.handoff_exit_code = None;
        state.handoff_auto_ended = false;
        state.handoff_pass = 0;
        let _ = compatibility::save(&self.prefix, state);
        self.log_milestone(
            "结论",
            &format!("{detail}；失败={failed}；未测或不适用={skipped}"),
        );
        self.boot_sync.flush();
        self.step = None;
        self.cancel_requested = false;
        self.cancel_hold_secs = 0.0;
        self.cancel_settings_restored = false;
    }

    /// Appends to the fast data-partition log ONLY (never mounts `GIZLETBOOT`).
    fn log_action(&self, kind: &str, detail: &str) {
        if let Some(state) = self.state.as_ref() {
            let _ = compatibility::append_data_log(
                &self.prefix,
                state,
                &format!("{kind} {}", compatibility::redacted_detail(detail)),
            );
        }
    }

    /// Appends to the data-partition log and schedules an asynchronous
    /// background mirror to `GIZLETBOOT/diagnostics/` so every step start/end
    /// and conclusion survives card removal without stalling UI rendering.
    fn log_milestone(&self, kind: &str, detail: &str) {
        if let Some(state) = self.state.as_ref() {
            let _ = compatibility::append_data_log(
                &self.prefix,
                state,
                &format!("{kind} {}", compatibility::redacted_detail(detail)),
            );
            self.boot_sync.enqueue(
                self.prefix.clone(),
                self.boot_dir_override.clone(),
            );
        }
    }
}

#[cfg(test)]
mod frame_performance_tests {
    use super::*;

    fn sample(dt_us: u64, total_us: u64, draw_us: u64) -> FrameSample {
        FrameSample {
            frame: 0,
            page: "Home",
            dt_us,
            input_us: 0,
            refresh_us: 0,
            update_us: 0,
            prepare_art_us: 0,
            prepare_font_us: 0,
            prepare_tile_us: 0,
            prepare_carousel_us: 0,
            draw_us,
            swap_us: 0,
            end_targets_us: 0,
            total_us,
            fbo_bakes: 0,
        }
    }

    #[test]
    fn uses_present_intervals_for_fps_and_stutter() {
        let mut perf = FramePerformance::default();
        perf.observe(sample(0, 80_000, 2_000));
        perf.observe(sample(16_000, 1_000, 2_000));
        perf.observe(sample(50_000, 1_000, 2_000));
        let summary = perf.summary();
        assert_eq!(perf.interval_count, 2);
        assert_eq!(perf.percentile_us(95), 50_000);
        assert_eq!(perf.over_20ms, 1);
        assert_eq!(perf.over_33ms, 1);
        assert_eq!(perf.over_50ms, 0);
        assert!(summary.contains("avg_fps=30.3"));
        assert!(summary.contains("stutter_gt20ms=1"));
        assert!(summary.contains("work_ms(avg/max)=27.33/80.00"));
        assert!(summary.contains("draw_ms(avg/max)=2.00/2.00"));
    }

    #[test]
    fn long_runs_keep_unbiased_reservoir_percentiles() {
        let mut perf = FramePerformance::default();
        perf.observe(sample(0, 2_000, 1_000));
        // First 4096 frames are fast 16 ms; next 12000 frames are slow 40 ms.
        // A naive prefix cap would still report p95 = 16 ms; reservoir sampling
        // must reflect the late-run 40 ms tail accurately.
        for _ in 0..4096 {
            perf.observe(sample(16_667, 2_000, 1_000));
        }
        for _ in 0..12_000 {
            perf.observe(sample(40_000, 2_000, 1_000));
        }
        assert_eq!(perf.interval_count, 16_096);
        assert_eq!(perf.intervals.len(), RESERVOIR_CAP);
        assert_eq!(perf.percentile_us(95), 40_000);
        assert_eq!(perf.percentile_us(99), 40_000);
    }

    #[test]
    fn a_long_present_interval_is_reported_as_a_hitch() {
        let mut perf = FramePerformance::default();
        perf.observe(sample(0, 2_000, 1_000));
        perf.observe(sample(300_000, 2_000, 1_000));
        assert_eq!(perf.interval_count, 1);
        assert_eq!(perf.max_interval_us, 300_000);
        assert_eq!(perf.over_50ms, 1);
    }
}

#[cfg(test)]
mod runner_tests {
    use super::*;
    use crate::storefront::{DetailView, StoreSection};
    use crate::system::{Battery, Charge, Missing, PowerAction, Snapshot};
    use gizlet_launcher::store::{Channel, Detail, Summary};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::SystemTime;

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let n = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("gizlet-runner-{tag}-{n}-{seq}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn fake_snapshot(brightness: f32, volume: f32) -> Snapshot {
        Snapshot {
            battery: Ok(Battery {
                percent: 80,
                charge: Charge::Discharging,
                power_mw: None,
                minutes_left: None,
            }),
            brightness: Ok(brightness),
            volume: Ok(volume),
            wifi: Err(Missing::NoHardware),
            bluetooth: Err(Missing::NoHardware),
            ssh: Err(Missing::NoHardware),
            usb_ports: Err(Missing::NoHardware),
            clock: Err(Missing::NoHardware),
            power: vec![PowerAction::Sleep, PowerAction::Reboot, PowerAction::PowerOff],
            freq: None,
            info: Default::default(),
            load: Default::default(),
            hostname: "gizlet-test".into(),
            can_rename: false,
            network: Vec::new(),
            usb: Vec::new(),
            usb_route: None,
            usb_audio: None,
            local_audio: Some(LocalAudioOutput::Speaker),
            audio_ready: true,
            audio_tuning: None,
            storage: None,
            tf1_storage: None,
            tf2: None,
            simulated: true,
            brightness_sets: 0,
            volume_sets: 0,
        }
    }

    fn make_app(prefix: PathBuf, brightness: f32, volume: f32) -> App {
        let mut app = App::with_prefix(prefix, None);
        let _rx = app.use_test_system();
        app.store.disable_network_for_test();
        app.snapshot = Some(fake_snapshot(brightness, volume));
        app
    }

    fn make_runner(prefix: &Path, boot: Option<PathBuf>) -> Runner {
        let suspend = prefix.join("suspend_success");
        std::fs::write(&suspend, "2\n").unwrap();
        Runner::with_options(prefix.to_path_buf(), boot, suspend, false)
    }

    fn install_dummy_app(prefix: &Path, id: &str) {
        let dir = prefix.join("device/packages/apps").join(id);
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        let entry = dir.join("bin/run");
        std::fs::write(&entry, "#!/bin/sh\nexit 0\n").unwrap();
        let manifest = serde_json::json!({
            "schema": 1,
            "id": id,
            "name": id,
            "version": "1.0.0",
            "runtime": 1,
            "target": gizlet_launcher::apps::device_target(),
            "tier": "lite",
            "entry": "bin/run"
        });
        std::fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
    }

    fn summary_game(id: &str, repo: &str, platform: &str) -> Summary {
        serde_json::from_value(serde_json::json!({
            "repo": repo,
            "id": id,
            "name": id,
            "kind": "app",
            "category": "game",
            "platform": platform,
            "version": "1.0.0",
            "description": "test game"
        }))
        .unwrap()
    }

    fn detail_with_install(summary: Summary) -> DetailView {
        let pkg: Detail = serde_json::from_value(serde_json::json!({
            "repo": summary.repo,
            "id": summary.id,
            "name": summary.name,
            "kind": "app",
            "category": "game",
            "platform": summary.platform,
            "version": "1.0.0",
            "description": "test game",
            "packages": [{
                "target": gizlet_launcher::apps::device_target(),
                "tier": "lite",
                "file": "game.gzl",
                "url": "https://example.invalid/game.gzl",
                "sha256": "0000000000000000000000000000000000000000000000000000000000000000",
                "size": 128
            }]
        }))
        .unwrap();
        DetailView {
            repo: summary.repo.clone(),
            preview: Some(summary),
            data: Load::Ready(pkg),
            focus: DetailFocus::Actions(0),
            viewer: None,
            about_step: 0,
            about_steps: std::cell::Cell::new(0),
            qr: None,
            channel: Some(Channel::Stable),
        }
    }

    fn step_frame(runner: &mut Runner, app: &mut App, mut input: Input, mut pad: RawPad, dt: f32) {
        runner.before_frame(&mut input, &mut pad, app, dt);
        let _ = app.update(&input, dt);
        runner.after_frame(app);
    }

    #[test]
    fn store_install_clears_query_advances_past_phase_2_and_passes_with_one_game() {
        let prefix = temp_dir("store-install");
        let boot = temp_dir("store-install-boot");
        let mut app = make_app(prefix.clone(), 0.7, 0.6);
        let game = summary_game("dev.example.one", "github.com/example/one", "native");
        app.store.set_browse_ready_for_test(vec![game.clone()]);
        app.redesign.search.store_query = "game".into();
        app.open_store();

        let mut runner = make_runner(&prefix, Some(boot.clone()));
        runner.start(Mode::Auto, Some(&mut app));
        let idx = Step::AUTO.iter().position(|s| *s == Step::StoreInstall).unwrap();
        runner.state.as_mut().unwrap().step_index = idx;

        // Drive until StoreDetail opens (verifies phase 0 -> 1 -> 2 -> 3 -> 4
        // after clearing the search query "game" to empty!).
        for _ in 0..80 {
            if app.page() == Page::StoreDetail {
                break;
            }
            step_frame(&mut runner, &mut app, Input::default(), RawPad::default(), 0.016);
        }
        assert_eq!(app.page(), Page::StoreDetail, "StoreInstall must advance past empty search phase 2");
        assert!(app.active_search_query().is_empty());

        // Simulate Store detail ready and installation completing on disk.
        app.store.disable_network_for_test();
        app.store.detail = Some(detail_with_install(game.clone()));
        install_dummy_app(&prefix, &game.id);
        app.apps = Library::new(prefix.clone()).scan();

        for _ in 0..60 {
            if runner.state.as_ref().unwrap().step_index > idx {
                break;
            }
            step_frame(&mut runner, &mut app, Input::default(), RawPad::default(), 0.016);
        }
        let result = runner
            .state
            .as_ref()
            .unwrap()
            .steps
            .iter()
            .find(|s| s.name == Step::StoreInstall.name())
            .expect("StoreInstall step result");
        assert_eq!(result.status, "passed", "1 installed game must pass, not become not_applicable");
        assert!(result.detail.contains("1 款游戏"));

        let _ = std::fs::remove_dir_all(prefix);
        let _ = std::fs::remove_dir_all(boot);
    }

    #[test]
    fn store_install_handles_offline_immediately_without_180s_timeout() {
        let prefix = temp_dir("store-offline");
        let mut app = make_app(prefix.clone(), 0.7, 0.6);
        app.open_store();
        app.store.section = StoreSection::All;
        app.store.set_browse_failed_for_test(StoreError::Offline);

        let mut runner = make_runner(&prefix, None);
        runner.start(Mode::Auto, Some(&mut app));
        let idx = Step::AUTO.iter().position(|s| *s == Step::StoreInstall).unwrap();
        runner.state.as_mut().unwrap().step_index = idx;

        for _ in 0..80 {
            if runner.state.as_ref().unwrap().step_index > idx {
                break;
            }
            step_frame(&mut runner, &mut app, Input::default(), RawPad::default(), 0.016);
        }
        let result = runner
            .state
            .as_ref()
            .unwrap()
            .steps
            .iter()
            .find(|s| s.name == Step::StoreInstall.name())
            .expect("StoreInstall offline result");
        assert_eq!(result.status, "untested");
        assert!(result.detail.contains("离线"));
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn store_install_fails_fast_when_install_job_vanishes_without_installing() {
        let prefix = temp_dir("store-job-fail");
        let mut app = make_app(prefix.clone(), 0.7, 0.6);
        let game = summary_game("dev.example.broken", "github.com/example/broken", "native");
        app.open_store();
        app.push(Page::StoreDetail);
        app.store.detail = Some(detail_with_install(game.clone()));

        let mut runner = make_runner(&prefix, None);
        runner.start(Mode::Auto, Some(&mut app));
        let idx = Step::AUTO.iter().position(|s| *s == Step::StoreInstall).unwrap();
        runner.state.as_mut().unwrap().step_index = idx;
        runner.begin_step();
        runner.store_phase = 5;
        runner.store_target = Some(StoreTarget {
            id: game.id.clone(),
            repo: game.repo.clone(),
            name: game.name.clone(),
        });
        runner.store_job_missing_secs = 0.0;

        // Run ~120 frames (~2.0 s) with no active job and no installed app:
        // must fail quickly after the 1.5 s grace window instead of waiting 180 s.
        for _ in 0..120 {
            if runner.state.as_ref().unwrap().step_index > idx {
                break;
            }
            step_frame(&mut runner, &mut app, Input::default(), RawPad::default(), 0.016);
        }
        let result = runner
            .state
            .as_ref()
            .unwrap()
            .steps
            .iter()
            .find(|s| s.name == Step::StoreInstall.name())
            .expect("StoreInstall vanished-job result");
        assert_eq!(result.status, "failed");
        assert!(runner.step_elapsed < 10.0);
        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn manual_step_does_not_timeout_after_30_seconds() {
        let prefix = temp_dir("manual-no-timeout");
        let mut app = make_app(prefix.clone(), 0.7, 0.6);
        app.open_diagnostics();
        app.push(Page::DisplayTest);

        let mut runner = make_runner(&prefix, None);
        runner.start(Mode::Manual, Some(&mut app));
        runner.state.as_mut().unwrap().step_index = 1; // ManualDisplay
        step_frame(&mut runner, &mut app, Input::default(), RawPad::default(), 0.016);
        assert!(runner.manual_entered);

        // Advance well beyond the 30 s auto timeout (120 s total).
        for _ in 0..120 {
            step_frame(&mut runner, &mut app, Input::default(), RawPad::default(), 1.0);
        }
        assert!(runner.active());
        assert_eq!(runner.step, Some(Step::ManualDisplay));
        assert!(runner.state.as_ref().unwrap().steps.is_empty());

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn manual_audio_start_verdict_is_consumed_and_never_saves_tuning() {
        let prefix = temp_dir("audio-verdict-consume");
        let mut app = make_app(prefix.clone(), 0.7, 0.6);
        app.push(Page::AudioTest);

        let mut runner = make_runner(&prefix, None);
        runner.start(Mode::Manual, Some(&mut app));
        runner.state.as_mut().unwrap().step_index = 2; // ManualAudio
        step_frame(&mut runner, &mut app, Input::default(), RawPad::default(), 0.016);
        assert!(runner.manual_entered);

        let mut input = Input {
            pressed: vec![Action::Start],
            held: vec![Action::Start],
            ..Default::default()
        };
        let mut pad = RawPad::default();
        runner.before_frame(&mut input, &mut pad, &mut app, 0.016);
        assert!(
            !input.pressed(Action::Start) && !input.held(Action::Start),
            "Start verdict key must be stripped before AudioTest sees it"
        );
        assert_eq!(runner.manual_item_index, 1);
        assert!(!prefix.join("device/settings/audio-tuning.json").exists());

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn manual_button_tests_start_select_l2_and_sticks_by_signal() {
        let prefix = temp_dir("manual-button-signals");
        let mut app = make_app(prefix.clone(), 0.7, 0.6);
        app.push(Page::ButtonTest);

        let mut runner = make_runner(&prefix, None);
        runner.start(Mode::Manual, Some(&mut app)); // ManualButton
        step_frame(&mut runner, &mut app, Input::default(), RawPad::default(), 0.016);
        assert!(runner.manual_entered);

        // Jump straight to L2 (10), R2 (11), Start (12), Select (13), LStick (14), RStick (15).
        runner.manual_item_index = 10;
        let signals: [(Input, RawPad); 6] = [
            (Input { pressed: vec![Action::L2], ..Default::default() }, RawPad::default()),
            (Input { pressed: vec![Action::R2], ..Default::default() }, RawPad::default()),
            (Input { pressed: vec![Action::Start], ..Default::default() }, RawPad::default()),
            (Input { pressed: vec![Action::Select], ..Default::default() }, RawPad::default()),
            (Input::default(), RawPad { axes: [0.9, 0.0, 0.0, 0.0, 0.0, 0.0], ..Default::default() }),
            (Input::default(), RawPad { axes: [0.0, 0.0, 0.0, -0.9, 0.0, 0.0], ..Default::default() }),
        ];
        for (input, pad) in signals {
            step_frame(&mut runner, &mut app, input, pad, 0.016);
        }
        assert_eq!(runner.manual_item_index, 16, "all 6 signals including Start/Select/L2/sticks must pass");
        assert!(!runner.manual_failed);
        assert!(!runner.manual_skipped);

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn handheld_cancel_combo_restores_non_5pct_values_and_records_auto_phase() {
        let prefix = temp_dir("handheld-cancel");
        // Non-5%-multiple original values would have oscillated forever under the old 0.001 slider loop.
        let mut app = make_app(prefix.clone(), 0.723, 0.417);

        let mut runner = make_runner(&prefix, None);
        runner.start(Mode::Auto, Some(&mut app));
        runner.original_brightness = Some(0.723);
        runner.original_volume = Some(0.417);
        // Frame 1 completes Step::Home immediately (already on Home); frame 2 begins Step::HomeBrowse.
        step_frame(&mut runner, &mut app, Input::default(), RawPad::default(), 0.016);
        step_frame(&mut runner, &mut app, Input::default(), RawPad::default(), 0.016);
        assert_eq!(runner.step, Some(Step::HomeBrowse));

        // Simulate brightness/volume having been lowered before cancel.
        app.snapshot.as_mut().unwrap().brightness = Ok(0.35);
        app.snapshot.as_mut().unwrap().volume = Ok(0.20);

        // Hold Start + Select for > 1.0 s (10 frames of 0.1 s + 1 final frame).
        for _ in 0..15 {
            let mut input = Input {
                held: vec![Action::Start, Action::Select],
                ..Default::default()
            };
            let mut pad = RawPad::default();
            runner.before_frame(&mut input, &mut pad, &mut app, 0.1);
            if !runner.active() {
                break;
            }
            let _ = app.update(&input, 0.1);
            runner.after_frame(&mut app);
        }
        let state = runner.state.as_ref().unwrap();
        assert_eq!(state.status, Status::Cancelled);
        let cancelled = state.steps.last().expect("cancelled step recorded");
        assert_eq!(cancelled.status, "cancelled");
        assert_eq!(cancelled.phase, "auto", "cancelling an auto step must not hardcode manual phase");
        assert!((app.snapshot.as_ref().unwrap().brightness.as_ref().copied().unwrap() - 0.723).abs() < 0.001);
        assert!((app.snapshot.as_ref().unwrap().volume.as_ref().copied().unwrap() - 0.417).abs() < 0.001);

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn manual_display_persists_original_brightness_for_crash_recovery() {
        let prefix = temp_dir("manual-display-recovery");
        let mut app = make_app(prefix.clone(), 0.85, 0.50);
        app.push(Page::DisplayTest);

        let mut runner = make_runner(&prefix, None);
        runner.start(Mode::Manual, Some(&mut app));
        runner.state.as_mut().unwrap().step_index = 1; // ManualDisplay
        step_frame(&mut runner, &mut app, Input::default(), RawPad::default(), 0.016);
        assert!(runner.manual_entered);

        // Verify original_brightness was persisted to disk, not only held in memory.
        let persisted = compatibility::load(&prefix).unwrap().unwrap();
        assert_eq!(persisted.original_brightness.as_deref(), Some("0.850"));

        // Simulate crash + Launcher restart with dimmed screen -> recover_with_app restores 0.85.
        app.snapshot = Some(fake_snapshot(0.20, 0.50));
        let mut restarted = make_runner(&prefix, None);
        restarted.recover_incomplete();
        assert!(restarted.recovery_pending);
        restarted.recover_with_app(&mut app);
        assert!(!restarted.recovery_pending);
        assert!((app.snapshot.as_ref().unwrap().brightness.as_ref().copied().unwrap() - 0.85).abs() < 0.001);
        assert_eq!(restarted.state.as_ref().unwrap().status, Status::Interrupted);

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn action_logs_never_mount_bootfs_and_boot_error_surfaces_toast() {
        let prefix = temp_dir("boot-sync-freq");
        let boot = temp_dir("boot-sync-dir");
        let mut app = make_app(prefix.clone(), 0.7, 0.6);

        let mut runner = make_runner(&prefix, Some(boot.clone()));
        runner.start(Mode::Auto, Some(&mut app));
        runner.flush_boot_log();
        let after_start = runner.boot_sync.sync_count();
        assert_eq!(after_start, 1);

        // Logging 25 per-action lines must NOT enqueue any boot-partition sync.
        for i in 0..25 {
            runner.log_action("动作", &format!("step-{i}"));
        }
        runner.flush_boot_log();
        assert_eq!(runner.boot_sync.sync_count(), after_start);

        // Pointing boot override at an unwritable file must surface an explicit toast.
        let bad_boot = prefix.join("bad-boot");
        std::fs::write(&bad_boot, b"not-a-dir").unwrap();
        runner.boot_dir_override = Some(bad_boot);
        runner.log_milestone("测试里程碑", "触发写卡失败");
        runner.flush_boot_log();
        step_frame(&mut runner, &mut app, Input::default(), RawPad::default(), 0.016);
        assert!(
            runner.last_boot_error_toasted.is_some(),
            "boot write failure must be surfaced to UI toast"
        );

        let _ = std::fs::remove_dir_all(prefix);
        let _ = std::fs::remove_dir_all(boot);
    }

    #[test]
    fn manual_hardware_detects_charging_and_suspend_signals_without_duplicate_headphone() {
        let prefix = temp_dir("manual-hw-signals");
        let mut app = make_app(prefix.clone(), 0.7, 0.6);
        app.open_diagnostics();

        let mut runner = make_runner(&prefix, None);
        runner.start(Mode::Manual, Some(&mut app));
        runner.state.as_mut().unwrap().step_index = 3; // ManualHardware
        step_frame(&mut runner, &mut app, Input::default(), RawPad::default(), 0.016);
        assert!(runner.manual_entered);
        assert_eq!(runner.manual_item_index, 0);
        assert_eq!(Step::ManualHardware.name(), "人工 → 充电与休眠唤醒");
        assert!(app.compat_hud.as_ref().is_some_and(|h| h.header.contains("1/2")));

        // Item 0: charging state change -> auto pass.
        step_frame(&mut runner, &mut app, Input::default(), RawPad::default(), 0.016);
        app.snapshot.as_mut().unwrap().battery.as_mut().unwrap().charge = Charge::Charging;
        step_frame(&mut runner, &mut app, Input::default(), RawPad::default(), 0.016);
        assert_eq!(runner.manual_item_index, 1, "charging toggle must advance item 0");
        assert!(app.compat_hud.as_ref().is_some_and(|h| h.header.contains("2/2")));

        // Item 1: suspend_stats/success increment -> auto pass and finish run.
        step_frame(&mut runner, &mut app, Input::default(), RawPad::default(), 0.016);
        std::fs::write(&runner.suspend_stats_path, "3\n").unwrap();
        step_frame(&mut runner, &mut app, Input::default(), RawPad::default(), 0.6);
        let result = runner
            .state
            .as_ref()
            .unwrap()
            .steps
            .iter()
            .find(|s| s.name == Step::ManualHardware.name())
            .expect("ManualHardware completed");
        assert_eq!(result.status, "passed");
        assert!(app.compat_hud.is_none(), "HUD must clear after manual step completes");

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn diagnostics_open_collects_without_writing_or_clobbering_boot_log() {
        let prefix = temp_dir("diag-open-no-race");
        let boot = temp_dir("diag-open-boot");
        let mut app = make_app(prefix.clone(), 0.7, 0.6);
        app.diagnostics.boot_dir_override = Some(boot.clone());
        app.open_diagnostics();

        let mut runner = make_runner(&prefix, Some(boot.clone()));
        runner.start(Mode::Auto, Some(&mut app));
        let idx = Step::AUTO.iter().position(|s| *s == Step::DiagnosticsOpen).unwrap();
        runner.state.as_mut().unwrap().step_index = idx;

        // Drive Step 19 (DiagnosticsOpen) to completion and run finish().
        for _ in 0..8 {
            step_frame(&mut runner, &mut app, Input::default(), RawPad::default(), 0.016);
            if !runner.active() {
                break;
            }
        }
        runner.flush_boot_log();

        assert!(!runner.active());
        assert!(
            !boot.join("diagnostics/hw-report.txt").exists(),
            "Step::DiagnosticsOpen must not auto-save hw-report.txt and race BootLogSyncer"
        );
        let boot_log = std::fs::read_to_string(boot.join("diagnostics/compatibility-test.log"))
            .expect("boot compatibility log written");
        assert!(boot_log.contains(Step::DiagnosticsOpen.name()));
        assert!(boot_log.contains("结论"));

        let _ = std::fs::remove_dir_all(prefix);
        let _ = std::fs::remove_dir_all(boot);
    }

    #[test]
    fn manual_button_rumble_l2_does_not_skip_and_missing_led_auto_marks_na() {
        use crate::input::Capabilities;
        let prefix = temp_dir("manual-rumble-led-na");
        let mut app = make_app(prefix.clone(), 0.7, 0.6);
        app.open_diagnostics();
        app.push(Page::ButtonTest);
        // Simulate a handheld with rumble motor but no gamepad RGB stick LEDs (e.g. R36S).
        app.button_test.enter(Capabilities {
            rumble: true,
            rumble_devices: 1,
            leds: Vec::new(),
        });

        let mut runner = make_runner(&prefix, None);
        runner.start(Mode::Manual, Some(&mut app));
        step_frame(&mut runner, &mut app, Input::default(), RawPad::default(), 0.016);
        assert!(runner.manual_entered);
        runner.manual_item_index = 16; // 震动反馈
        runner.manual_prompted = false;
        runner.manual_signal_seen = false;
        runner.manual_signal_note = None;

        // Pulling L2 during rumble test must trigger advisory signal (NOT skip item 16!).
        let l2_input = Input {
            pressed: vec![Action::L2],
            held: vec![Action::L2],
            ..Default::default()
        };
        let l2_pad = RawPad {
            axes: [0.0, 0.0, 0.0, 0.0, 0.85, 0.0],
            ..Default::default()
        };
        step_frame(&mut runner, &mut app, l2_input, l2_pad, 0.016);
        assert_eq!(runner.manual_item_index, 16, "L2 rumble trigger must not skip item 16");
        assert!(runner.manual_signal_seen);
        assert!(app.compat_hud.as_ref().is_some_and(|h| h.signal_seen && h.controls.contains("R1 跳过")));

        // Pressing Start passes item 16 -> item 17 (RGB LED) auto-marks not_applicable -> leaves ButtonTest.
        let start_input = Input {
            pressed: vec![Action::Start],
            held: vec![Action::Start],
            ..Default::default()
        };
        step_frame(&mut runner, &mut app, start_input, RawPad::default(), 0.016);
        assert!(runner.manual_leave_pending, "missing LED must auto-complete ButtonTest without blocking");
        assert_eq!(runner.manual_na_labels, vec!["摇杆灯光"]);
        assert_eq!(runner.manual_decision, Some("passed"));
        assert!(app.compat_hud.is_none());

        // Hold B frames to exit Page::ButtonTest and verify final recorded step status is passed.
        for _ in 0..40 {
            step_frame(&mut runner, &mut app, Input::default(), RawPad::default(), 0.1);
            if runner.state.as_ref().unwrap().steps.iter().any(|s| s.name == Step::ManualButton.name()) {
                break;
            }
        }
        let result = runner
            .state
            .as_ref()
            .unwrap()
            .steps
            .iter()
            .find(|s| s.name == Step::ManualButton.name())
            .expect("ManualButton completed");
        assert_eq!(result.status, "passed");
        assert!(result.detail.contains("摇杆灯光"));

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn manual_display_and_audio_ignore_accidental_b_and_keep_persistent_hud() {
        let prefix = temp_dir("manual-b-guard-hud");
        let mut app = make_app(prefix.clone(), 0.7, 0.6);
        app.open_diagnostics();
        app.push(Page::DisplayTest);

        let mut runner = make_runner(&prefix, None);
        runner.start(Mode::Manual, Some(&mut app));
        runner.state.as_mut().unwrap().step_index = 1; // ManualDisplay
        step_frame(&mut runner, &mut app, Input::default(), RawPad::default(), 0.016);
        assert!(runner.manual_entered);
        assert!(app.compat_hud.as_ref().is_some_and(|h| h.header.contains("1/1")));

        // Even after toasts expire (> 3s) and user accidentally taps B, HUD stays and page does not exit.
        for _ in 0..5 {
            step_frame(&mut runner, &mut app, Input::default(), RawPad::default(), 1.0);
        }
        assert!(app.toasts.is_empty(), "transient toast should have faded");
        assert!(app.compat_hud.is_some(), "persistent manual HUD must remain visible");
        assert!(app.compat_hud_visible());

        // Pressing X on DisplayTest hides both DisplayTest's HUD and the compat banner
        // so all pixels under the banner can be inspected, while keeping the test active.
        let x_input = Input {
            pressed: vec![Action::X],
            held: vec![Action::X],
            ..Default::default()
        };
        step_frame(&mut runner, &mut app, x_input, RawPad::default(), 0.016);
        assert!(!app.display_test.show_hud);
        assert!(app.compat_hud.is_some(), "manual test item state must stay active");
        assert!(
            !app.compat_hud_visible(),
            "compat banner must hide with DisplayTest HUD when X/Y is toggled"
        );
        let y_input = Input {
            pressed: vec![Action::Y],
            held: vec![Action::Y],
            ..Default::default()
        };
        step_frame(&mut runner, &mut app, y_input, RawPad::default(), 0.016);
        assert!(app.display_test.show_hud);
        assert!(app.compat_hud_visible());

        let b_input = Input {
            pressed: vec![Action::B],
            held: vec![Action::B],
            ..Default::default()
        };
        step_frame(&mut runner, &mut app, b_input, RawPad::default(), 0.016);
        assert_eq!(app.page(), Page::DisplayTest, "accidental B must not exit ManualDisplay");
        assert!(runner.state.as_ref().unwrap().steps.is_empty());

        // Same guard on ManualAudio when playback is stopped.
        let mut app_audio = make_app(prefix.clone(), 0.7, 0.6);
        app_audio.open_diagnostics();
        app_audio.push(Page::AudioTest);
        let mut runner_audio = make_runner(&prefix, None);
        runner_audio.start(Mode::Manual, Some(&mut app_audio));
        runner_audio.state.as_mut().unwrap().step_index = 2; // ManualAudio
        step_frame(&mut runner_audio, &mut app_audio, Input::default(), RawPad::default(), 0.016);
        assert!(runner_audio.manual_entered);
        assert!(app_audio.compat_hud.as_ref().is_some_and(|h| h.header.contains("1/2")));

        let b_audio = Input {
            pressed: vec![Action::B],
            held: vec![Action::B],
            ..Default::default()
        };
        step_frame(&mut runner_audio, &mut app_audio, b_audio, RawPad::default(), 0.016);
        assert_eq!(app_audio.page(), Page::AudioTest, "accidental B must not exit ManualAudio");

        // Advance to item 1 (headphone switch) and verify headphone detection works in ManualAudio.
        let start_audio = Input {
            pressed: vec![Action::Start],
            held: vec![Action::Start],
            ..Default::default()
        };
        step_frame(&mut runner_audio, &mut app_audio, start_audio, RawPad::default(), 0.016);
        assert_eq!(runner_audio.manual_item_index, 1);
        step_frame(&mut runner_audio, &mut app_audio, Input::default(), RawPad::default(), 0.016);
        app_audio.snapshot.as_mut().unwrap().local_audio = Some(LocalAudioOutput::Headphones);
        step_frame(&mut runner_audio, &mut app_audio, Input::default(), RawPad::default(), 0.016);
        assert!(runner_audio.manual_signal_seen, "ManualAudio must detect headphone switch");
        assert!(app_audio.compat_hud.as_ref().is_some_and(|h| h.signal_seen));

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn diagnostics_open_fails_when_systemd_has_failed_units() {
        let prefix = temp_dir("diag-failed-units");
        let mut app = make_app(prefix.clone(), 0.7, 0.6);
        app.open_diagnostics();

        let mut runner = make_runner(&prefix, None);
        runner.start(Mode::Auto, Some(&mut app));
        let idx = Step::AUTO.iter().position(|s| *s == Step::DiagnosticsOpen).unwrap();
        runner.state.as_mut().unwrap().step_index = idx;

        runner.begin_step();
        let mut report = gizlet_launcher::diagnostics::report::simulated_report();
        report.connectivity.failed_units.push("gizlet-audio.service".into());
        runner.diagnostics_waiting = true;
        app.diagnostics.report = Some(report);
        runner.after_frame(&mut app);

        let result = runner
            .state
            .as_ref()
            .unwrap()
            .steps
            .iter()
            .find(|s| s.name == Step::DiagnosticsOpen.name())
            .expect("DiagnosticsOpen recorded");
        assert_eq!(result.status, "failed");
        assert!(result.detail.contains("gizlet-audio.service"));

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn app_launch_verifies_save_change_reload_and_shelf_focus() {
        let prefix = temp_dir("app-launch-reload");
        install_dummy_app(&prefix, "dev.example.savegame");
        let mut app = make_app(prefix.clone(), 0.7, 0.6);
        app.redesign.home_view = HomeView::Shelf;
        app.refocus_home(Some("dev.example.savegame"));
        assert_eq!(
            app.compatibility_home_focused_id().as_deref(),
            Some("dev.example.savegame")
        );

        let mut state = State::new("run-handoff".into(), Mode::Auto, Step::AUTO.len());
        state.step_index = Step::AUTO.iter().position(|s| *s == Step::AppLaunch).unwrap();
        state.current_step = Some(Step::AppLaunch.name().into());
        state.expected_app = Some("dev.example.savegame".into());
        state.handoff_returned = true;
        state.handoff_exit_code = Some(0);
        state.handoff_auto_ended = true;
        compatibility::save(&prefix, &mut state).unwrap();

        // Create a save file while the game ran -> pass 0 should trigger pass 1 reload!
        let save_dir = Library::new(prefix.clone()).saves("dev.example.savegame");
        std::fs::create_dir_all(&save_dir).unwrap();
        std::fs::write(save_dir.join("slot1.sav"), b"progress-v1").unwrap();

        let mut runner = make_runner(&prefix, None);
        runner.allow_handoff_in_desktop = true;
        runner.recover_incomplete();
        assert!(runner.handoff_check_pending);

        for _ in 0..20 {
            step_frame(&mut runner, &mut app, Input::default(), RawPad::default(), 0.016);
            if runner.state.as_ref().unwrap().handoff_pass == 1 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(runner.state.as_ref().unwrap().handoff_pass, 1, "save change must schedule pass 2 reload");

        // Simulate return from pass 2 -> completes as passed.
        runner.handoff_check_pending = true;
        runner.launch_sent = false;
        runner.state.as_mut().unwrap().handoff_returned = true;
        runner.state.as_mut().unwrap().handoff_auto_ended = true;
        for _ in 0..20 {
            step_frame(&mut runner, &mut app, Input::default(), RawPad::default(), 0.016);
            if runner.state.as_ref().unwrap().steps.iter().any(|s| s.name == Step::AppLaunch.name()) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let result = runner
            .state
            .as_ref()
            .unwrap()
            .steps
            .iter()
            .find(|s| s.name == Step::AppLaunch.name())
            .expect("AppLaunch passed");
        assert_eq!(result.status, "passed");
        assert!(result.detail.contains("二次启动读档"));

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn settings_categories_enters_moves_focus_and_returns() {
        let prefix = temp_dir("settings-cats");
        let mut app = make_app(prefix.clone(), 0.7, 0.6);
        app.push(Page::Settings);

        let mut runner = make_runner(&prefix, None);
        runner.start(Mode::Auto, Some(&mut app));
        let idx = Step::AUTO.iter().position(|s| *s == Step::SettingsCategories).unwrap();
        runner.state.as_mut().unwrap().step_index = idx;

        // Drive the first category through enter -> focus move -> return.
        let mut saw_in_content = false;
        let mut saw_moved = false;
        for _ in 0..40 {
            step_frame(&mut runner, &mut app, Input::default(), RawPad::default(), 0.016);
            if app.settings_in_content() {
                saw_in_content = true;
            }
            if runner.category_moved {
                saw_moved = true;
            }
            if runner.category_index >= 1 {
                break;
            }
        }
        assert!(saw_in_content);
        assert!(saw_moved, "categories with >1 item should exercise Down navigation before returning");
        assert!(runner.category_index >= 1);

        let _ = std::fs::remove_dir_all(prefix);
    }

    fn install_dummy_missing_rom_app(prefix: &Path, id: &str) {
        let dir = prefix.join("device/packages/apps").join(id);
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        std::fs::write(dir.join("bin/run"), "#!/bin/sh\nexit 0\n").unwrap();
        let manifest = serde_json::json!({
            "schema": 5,
            "kind": "app",
            "id": id,
            "name": id,
            "version": "1.0.0",
            "runtime": 1,
            "target": gizlet_launcher::apps::device_target(),
            "tier": "lite",
            "entry": "bin/run",
            "assets": [{
                "name": "rom",
                "kind": "file",
                "mount": "rom.sfc",
                "download": false,
                "required": true
            }]
        });
        std::fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
    }

    #[test]
    fn app_launch_skips_unplayable_focused_app_and_focuses_playable_installed_app() {
        let prefix = temp_dir("app-launch-skip-missing-rom");
        install_dummy_app(&prefix, "dev.example.playable");
        install_dummy_missing_rom_app(&prefix, "dev.example.missing-rom");
        let mut app = make_app(prefix.clone(), 0.7, 0.6);
        app.redesign.home_view = HomeView::List;
        app.refocus_home_list(Some("dev.example.missing-rom"));
        assert_eq!(
            app.compatibility_home_focused_id().as_deref(),
            Some("dev.example.missing-rom")
        );
        assert!(!app.compatibility_is_launch_ready("dev.example.missing-rom"));
        assert!(app.compatibility_is_launch_ready("dev.example.playable"));

        let mut runner = make_runner(&prefix, None);
        runner.allow_handoff_in_desktop = true;
        runner.start(Mode::Auto, Some(&mut app));
        let idx = Step::AUTO.iter().position(|s| *s == Step::AppLaunch).unwrap();
        runner.state.as_mut().unwrap().step_index = idx;
        runner.state.as_mut().unwrap().installed_this_run = vec![
            "dev.example.playable".into(),
            "dev.example.missing-rom".into(),
        ];
        runner.store_installed = vec![
            "dev.example.playable".into(),
            "dev.example.missing-rom".into(),
        ];

        for _ in 0..80 {
            step_frame(&mut runner, &mut app, Input::default(), RawPad::default(), 0.016);
            if app.is_launching() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }

        assert!(app.dialog.is_none(), "must not trigger missing-ROM dialog");
        assert!(app.is_launching(), "must focus and launch the playable installed app");
        assert_eq!(
            runner.state.as_ref().unwrap().expected_app.as_deref(),
            Some("dev.example.playable")
        );
        assert_eq!(
            app.compatibility_home_focused_id().as_deref(),
            Some("dev.example.playable")
        );

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn blocking_dialog_is_dismissed_before_settings_navigation() {
        let prefix = temp_dir("dialog-guard");
        let mut app = make_app(prefix.clone(), 0.7, 0.6);
        app.dialog = Some(crate::app::Dialog {
            title: "Missing ROM".into(),
            buttons: vec![("Cancel".into(), crate::app::DialogAction::Close)],
            focus: 0,
            opened: 0.0,
        });

        let mut runner = make_runner(&prefix, None);
        runner.start(Mode::Auto, Some(&mut app));
        let idx = Step::AUTO.iter().position(|s| *s == Step::Settings).unwrap();
        runner.state.as_mut().unwrap().step_index = idx;

        for _ in 0..60 {
            step_frame(&mut runner, &mut app, Input::default(), RawPad::default(), 0.016);
            if app.page() == Page::Settings {
                break;
            }
        }
        assert!(app.dialog.is_none(), "blocking dialog must be dismissed with B");
        assert_eq!(app.page(), Page::Settings, "Settings must be reached after dismissing dialog");

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn app_launch_fails_fast_and_dismisses_blocking_dialog() {
        let prefix = temp_dir("app-launch-dialog-failfast");
        let mut app = make_app(prefix.clone(), 0.7, 0.6);
        let mut runner = make_runner(&prefix, None);
        runner.allow_handoff_in_desktop = true;
        runner.start(Mode::Auto, Some(&mut app));
        let idx = Step::AUTO.iter().position(|s| *s == Step::AppLaunch).unwrap();
        runner.state.as_mut().unwrap().step_index = idx;
        runner.begin_step();
        runner.launch_sent = true;
        app.dialog = Some(crate::app::Dialog {
            title: "Missing required ROM\nBind a local file first".into(),
            buttons: vec![("Cancel".into(), crate::app::DialogAction::Close)],
            focus: 0,
            opened: 0.0,
        });

        runner.after_frame(&mut app);

        assert!(app.dialog.is_none(), "blocking launch dialog must be cleared immediately");
        let result = runner
            .state
            .as_ref()
            .unwrap()
            .steps
            .iter()
            .find(|s| s.name == Step::AppLaunch.name())
            .expect("AppLaunch recorded failure");
        assert_eq!(result.status, "failed");
        assert!(result.detail.contains("Missing required ROM"));

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn target_item_action_navigates_up_when_focus_is_below_target() {
        let prefix = temp_dir("settings-item-up");
        let mut app = make_app(prefix.clone(), 0.7, 0.6);
        app.push(Page::Settings);
        // Open Category::System and move focus to the bottom row (below HardwareDiagnostics).
        let sys_idx = app
            .categories()
            .iter()
            .position(|c| *c == Category::System)
            .unwrap();
        app.focus.category = sys_idx;
        app.focus.in_content = true;
        let items = app.settings_items(Category::System);
        let diag_idx = items
            .iter()
            .position(|item| item.id == ItemId::HardwareDiagnostics)
            .expect("System category has HardwareDiagnostics");
        assert!(items.len() > diag_idx + 1, "expected items below HardwareDiagnostics");
        app.focus.item = items.len() - 1;
        assert_eq!(
            app.settings_item_step_direction(ItemId::HardwareDiagnostics),
            Some(Action::Up)
        );

        let mut runner = make_runner(&prefix, None);
        runner.start(Mode::Auto, Some(&mut app));
        let idx = Step::AUTO.iter().position(|s| *s == Step::DiagnosticsOpen).unwrap();
        runner.state.as_mut().unwrap().step_index = idx;

        for _ in 0..120 {
            step_frame(&mut runner, &mut app, Input::default(), RawPad::default(), 0.016);
            if app.page() == Page::Diagnostics {
                break;
            }
        }
        assert_eq!(app.page(), Page::Diagnostics, "must step Up to reach HardwareDiagnostics");

        let _ = std::fs::remove_dir_all(prefix);
    }

    #[test]
    fn manual_button_dpad_ignores_left_stick_deflection() {
        let prefix = temp_dir("dpad-stick-separation");
        let mut app = make_app(prefix.clone(), 0.7, 0.6);
        app.open_diagnostics();
        app.push(Page::ButtonTest);

        let mut runner = make_runner(&prefix, None);
        runner.start(Mode::Manual, Some(&mut app));
        runner.begin_step();
        runner.manual_entered = true;
        runner.manual_ready = true;

        // Left stick tilted up synthesizes Action::Up, which must NOT pass D-pad Up.
        let mut stick_pad = RawPad::default();
        stick_pad.axes[1] = -0.9;
        let mut stick_input = Input::default();
        stick_input.pressed.push(Action::Up);
        step_frame(&mut runner, &mut app, stick_input, stick_pad, 0.016);
        assert_eq!(runner.manual_item_index, 0, "left stick deflection must not pass D-pad Up");

        // Actual D-pad Up button passes item 0.
        let mut dpad_pad = RawPad::default();
        dpad_pad.set(Button::Up);
        let mut dpad_input = Input::default();
        dpad_input.pressed.push(Action::Up);
        step_frame(&mut runner, &mut app, dpad_input, dpad_pad, 0.016);
        assert_eq!(runner.manual_item_index, 1, "actual D-pad Up must advance item");

        let _ = std::fs::remove_dir_all(prefix);
    }
}
