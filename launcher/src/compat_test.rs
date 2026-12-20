//! The Launcher-side driver for `gizlet test`.
//!
//! It injects the same Actions that a controller would produce, observes the
//! resulting page and focused Settings row, and persists every transition.
//! The runner intentionally stays in the Launcher process because a handoff to
//! a game ends this process and the session starts it again from the state file.

use crate::app::{
    App, Category, DiagQuickJump, DiagnosticsRow, Drawer, HomeView, ItemId, ItemValue, Page,
};
use crate::frame_log::FrameSample;
use crate::input::{Action, Input, RawPad};
use gizlet_launcher::compatibility::{self, Mode, State, Status, StepResult};
use std::path::PathBuf;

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
    AppLaunch,
    DiagnosticsOpen,
    ManualButton,
    ManualDisplay,
    ManualAudio,
}

impl Step {
    const AUTO: [Self; 18] = [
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
        Self::AppLaunch,
        Self::DiagnosticsOpen,
    ];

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
            Self::AppLaunch => "我的口袋 → 启动应用并返回",
            Self::DiagnosticsOpen => "设置 → 硬件诊断",
            Self::ManualButton => "人工 → 按键、摇杆、震动与灯",
            Self::ManualDisplay => "人工 → 屏幕色彩与亮度",
            Self::ManualAudio => "人工 → 扬声器与耳机",
        }
    }
}

#[derive(Default)]
struct FramePerformance {
    presented: u64,
    interval_us: u64,
    interval_count: u64,
    max_interval_us: u64,
    work_us: u64,
    max_work_us: u64,
    draw_us: u64,
    max_draw_us: u64,
    over_16ms: u64,
    over_33ms: u64,
    over_50ms: u64,
    intervals: Vec<u64>,
    have_previous_present: bool,
}

impl FramePerformance {
    fn reset(&mut self) {
        *self = Self::default();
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
            self.over_16ms += u64::from(sample.dt_us > 16_667);
            self.over_33ms += u64::from(sample.dt_us > 33_333);
            self.over_50ms += u64::from(sample.dt_us > 50_000);
            if self.intervals.len() < 4096 {
                self.intervals.push(sample.dt_us);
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
            "presented_frames={} intervals={} avg_fps={fps:.1} present_ms(p95/p99/max)={:.2}/{:.2}/{:.2} work_ms(avg/max)={avg_work_ms:.2}/{:.2} draw_ms(avg/max)={:.2}/{:.2} stutter_gt16ms={} stutter_gt33ms={} stutter_gt50ms={}",
            self.presented,
            self.interval_count,
            self.percentile_us(95) as f64 / 1000.0,
            self.percentile_us(99) as f64 / 1000.0,
            self.max_interval_us as f64 / 1000.0,
            self.max_work_us as f64 / 1000.0,
            if self.presented == 0 { 0.0 } else { self.draw_us as f64 / self.presented as f64 / 1000.0 },
            self.max_draw_us as f64 / 1000.0,
            self.over_16ms,
            self.over_33ms,
            self.over_50ms,
        )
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
        assert_eq!(perf.over_16ms, 1);
        assert_eq!(perf.over_33ms, 1);
        assert_eq!(perf.over_50ms, 0);
        assert!(summary.contains("avg_fps=30.3"));
        assert!(summary.contains("work_ms(avg/max)=27.33/80.00"));
        assert!(summary.contains("draw_ms(avg/max)=2.00/2.00"));
    }

    #[test]
    fn long_runs_keep_fps_count_beyond_percentile_reservoir() {
        let mut perf = FramePerformance::default();
        perf.observe(sample(0, 2_000, 1_000));
        for _ in 0..4097 {
            perf.observe(sample(16_667, 2_000, 1_000));
        }
        assert_eq!(perf.interval_count, 4097);
        assert_eq!(perf.intervals.len(), 4096);
        let summary = perf.summary();
        assert!(summary.contains("avg_fps=60.0"));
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

pub struct Runner {
    prefix: PathBuf,
    state: Option<State>,
    step: Option<Step>,
    cooldown: u8,
    sub: u8,
    manual_entered: bool,
    original_brightness: Option<f32>,
    original_volume: Option<f32>,
    cancel_requested: bool,
    cancel_restore: u8,
    step_elapsed: f64,
    category_index: usize,
    category_entered: bool,
    category_returning: bool,
    browse_phase: u8,
    manual_ready: bool,
    manual_decision: Option<&'static str>,
    pending_verdict: Option<&'static str>,
    cancelled_step: Option<String>,
    diagnostics_waiting: bool,
    recovery_pending: bool,
    performance: FramePerformance,
}

impl Runner {
    pub fn load(prefix: PathBuf) -> Self {
        let state = compatibility::load(&prefix).ok().flatten();
        let mut runner = Self {
            prefix,
            state: state.clone(),
            step: None,
            cooldown: 0,
            sub: 0,
            manual_entered: false,
            original_brightness: state
                .as_ref()
                .and_then(|s| s.original_brightness.as_deref())
                .and_then(|value| value.parse().ok()),
            original_volume: state
                .as_ref()
                .and_then(|s| s.original_volume.as_deref())
                .and_then(|value| value.parse().ok()),
            cancel_requested: false,
            cancel_restore: 0,
            step_elapsed: 0.0,
            category_index: 0,
            category_entered: false,
            category_returning: false,
            browse_phase: 0,
            manual_ready: false,
            manual_decision: None,
            pending_verdict: None,
            cancelled_step: None,
            diagnostics_waiting: false,
            recovery_pending: false,
            performance: FramePerformance::default(),
        };
        runner.recover_incomplete();
        runner
    }

    pub fn active(&self) -> bool {
        self.state
            .as_ref()
            .is_some_and(|s| !self.recovery_pending && matches!(s.status, Status::Running | Status::Cancelling))
    }

    pub fn poll_request(&mut self) {
        if compatibility::take_cancel() && self.active() {
            self.cancel_requested = true;
            self.cancel_restore = 0;
            self.cancelled_step =
                self.step
                    .take()
                    .map(|step| step.name().to_owned())
                    .or_else(|| {
                        self.state
                            .as_ref()
                            .and_then(|state| state.current_step.clone())
                    });
            self.sub = 0;
            if let Some(state) = self.state.as_mut() {
                state.status = Status::Cancelling;
                let _ = compatibility::save(&self.prefix, state);
            }
            self.log("取消", "收到取消请求，先恢复亮度和音量");
        }
        if self.active() {
            if compatibility::take_request().is_some() {
                self.log("拒绝", "已有兼容性测试运行，忽略重叠启动请求");
            }
            return;
        }
        let Some(mode) = compatibility::take_request() else {
            return;
        };
        self.start(mode);
    }

    fn start(&mut self, mode: Mode) {
        let run_id = format!("run-{}", compatibility::timestamp());
        let count = match mode {
            Mode::Auto => Step::AUTO.len(),
            Mode::Manual => 3,
            Mode::All => Step::AUTO.len() + 3,
        };
        let mut state = State::new(run_id, mode, count);
        let _ = compatibility::take_verdict();
        let _ = compatibility::save(&self.prefix, &mut state);
        let _ = compatibility::clear_log(&self.prefix, &state);
        self.state = Some(state);
        self.step = None;
        self.sub = 0;
        self.manual_entered = false;
        self.manual_ready = false;
        self.manual_decision = None;
        self.step_elapsed = 0.0;
        self.category_index = 0;
        self.category_entered = false;
        self.category_returning = false;
        self.browse_phase = 0;
        self.performance.reset();
        self.original_brightness = None;
        self.original_volume = None;
        self.cancel_requested = false;
        self.cancel_restore = 0;
        self.log("开始测试", "模式已启动；每步有页面、焦点、结果与帧间隔记录");
    }

    fn recover_incomplete(&mut self) {
        let Some(mut state) = self.state.take() else {
            return;
        };
        if !matches!(state.status, Status::Running | Status::Cancelling) {
            self.state = Some(state);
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
            state.handoff_returned = false;
            state.expected_app = None;
            state.steps.push(StepResult {
                name: Step::AppLaunch.name().into(),
                phase: "auto".into(),
                status: "passed".into(),
                detail: "应用已退出并返回 Launcher，继续检查原页面".into(),
                started_at: state.updated_at.clone(),
                ended_at: Some(compatibility::timestamp()),
                duration_ms: 0,
                expected: "应用进程结束后返回 Launcher".into(),
                actual: "收到匹配的 Launcher 返回标记".into(),
            });
            state.step_index = state.step_index.saturating_add(1);
            state.current_step = None;
            state.status = Status::Running;
            let _ = compatibility::save(&self.prefix, &mut state);
            self.state = Some(state);
            self.log("恢复", "应用返回已确认");
            return;
        }

        // Keep the saved reversible values until App exists. The first frame
        // restores them before recording the interrupted step.
        self.recovery_pending = true;
        self.state = Some(state);
    }

    pub fn recover_with_app(&mut self, app: &mut App) {
        if !self.recovery_pending { return; }
        app.restore_compatibility_settings(self.original_brightness, self.original_volume);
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
            let _ = compatibility::save(&self.prefix, &mut state);
            self.state = Some(state);
            self.log("恢复", &format!("上一步中断并已清理：{name}"));
        }
        self.recovery_pending = false;
    }

    fn current_step(&self) -> Option<Step> {
        let state = self.state.as_ref()?;
        let index = state.step_index;
        if state.mode == Mode::Manual {
            return [Step::ManualButton, Step::ManualDisplay, Step::ManualAudio]
                .get(index)
                .copied();
        }
        if index < Step::AUTO.len() {
            Some(Step::AUTO[index])
        } else if state.mode == Mode::Auto {
            None
        } else {
            [Step::ManualButton, Step::ManualDisplay, Step::ManualAudio]
                .get(index - Step::AUTO.len())
                .copied()
        }
    }

    fn begin_step(&mut self) {
        let Some(step) = self.current_step() else {
            self.finish(Status::Completed, "自动和人工步骤完成");
            return;
        };
        if self.step == Some(step) {
            return;
        }
        self.step = Some(step);
        self.sub = 0;
        self.step_elapsed = 0.0;
        self.category_entered = false;
        self.category_returning = false;
        self.browse_phase = 0;
        self.manual_entered = false;
        self.manual_ready = false;
        self.manual_decision = if matches!(step, Step::ManualButton | Step::ManualDisplay | Step::ManualAudio) {
            self.pending_verdict.take()
        } else {
            None
        };
        self.performance.reset();
        if let Some(state) = self.state.as_mut() {
            state.current_step = Some(step.name().into());
            let _ = compatibility::save(&self.prefix, state);
        }
        self.log("开始", step.name());
    }

    pub fn before_frame(&mut self, input: &mut Input, _pad: &mut RawPad, app: &mut App, dt: f32) {
        self.poll_request();
        if !self.active() {
            return;
        }
        if let Some(verdict) = compatibility::take_verdict() {
            let decision = match verdict.as_str() {
                "passed" => "passed",
                "failed" => "failed",
                "skipped" => "skipped",
                _ => unreachable!(),
            };
            if self.manual_ready && self.manual_entered {
                self.manual_decision = Some(decision);
                self.log("人工判定", &format!("收到 {verdict}，应用到当前人工页面"));
            } else {
                self.pending_verdict = Some(decision);
                self.log("人工判定", &format!("收到 {verdict}，等当前人工页面显示后应用"));
            }
        }
        if self.cancel_requested {
            if app.page() == Page::ButtonTest {
                input.pressed.push(Action::B);
                input.held.push(Action::B);
                return;
            }
            if let Some(action) = self.cancel_action_for(app) {
                input.pressed.push(action);
                input.held.push(action);
                self.cooldown = 5;
            }
            return;
        }
        self.begin_step();
        if !self.active() {
            return;
        }
        self.step_elapsed += f64::from(dt);
        if self.step_elapsed > 30.0 {
            app.restore_compatibility_settings(self.original_brightness, self.original_volume);
            self.log("清理", "步骤超时，先恢复亮度和音量");
            self.fail_current(
                "步骤超时",
                "预期页面和焦点在 30 秒内到达",
                app.page().name(),
            );
            return;
        }

        if self.manual_ready && self.manual_entered {
            let decision = if input.pressed(Action::Start) {
                Some("passed")
            } else if input.pressed(Action::Select) {
                Some("failed")
            } else if input.pressed(Action::L2) {
                Some("skipped")
            } else {
                None
            };
            if let Some(decision) = decision {
                self.manual_decision = Some(decision);
                input.pressed.push(Action::B);
                input.held.push(Action::B);
                return;
            }
        }

        if app.page() == Page::ButtonTest && !matches!(self.step, Some(Step::ManualButton)) {
            input.held.push(Action::B);
            return;
        }
        if self.cooldown > 0 {
            self.cooldown -= 1;
            return;
        }
        let Some(step) = self.step else {
            return;
        };
        if let Some(action) = self.action_for(step, app) {
            self.log(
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
                    && app.redesign.home_view == HomeView::List => self.browse_phase = 3,
                2 if app.redesign.drawer == Drawer::None
                    && app.redesign.home_view == HomeView::List =>
                {
                    self.browse_phase = 3
                }
                3 if matches!(app.redesign.drawer, Drawer::HomeFilter | Drawer::Search) => self.browse_phase = 4,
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
                self.log("分类完成", category.key());
                self.category_returning = false;
                self.category_entered = false;
                if self.category_index + 1 == Category::ALL.len() {
                    self.complete_step("21 个设置分类逐一进入并返回");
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
                1 if app.keyboard.is_some() => self.browse_phase = 2,
                2 if app.keyboard.is_none() => {
                    self.complete_step("打开商店搜索并取消返回，未接受安装或敏感提示");
                }
                _ => {}
            },
            Step::AppLaunch => {
                // The expected app return is recorded by main.rs across the
                // normal Launcher process handoff. No page-only pass is valid.
            }
            Step::DiagnosticsOpen if app.page() == Page::Diagnostics => {
                let simulated = app
                    .snapshot
                    .as_ref()
                    .is_some_and(|snapshot| snapshot.simulated);
                if !self.diagnostics_waiting {
                    // Do not reuse a report from a previous compatibility run.
                    app.diagnostics.report = None;
                    app.diagnostics.request_report(&self.prefix, simulated);
                    self.log("系统探针", "已请求本轮硬件、休眠、CPU/GPU、存储与视频诊断报告");
                    self.diagnostics_waiting = true;
                }
                if app.diagnostics.report.is_some() {
                    self.complete_step("硬件诊断页已打开，系统探针报告已完成");
                } else if self.step_elapsed > 15.0 && !app.diagnostics.busy() {
                    self.complete_step_status("untested", "系统探针未在 15 秒内返回报告");
                }
            }
            Step::ManualButton | Step::ManualDisplay | Step::ManualAudio => {
                let page = match step {
                    Step::ManualButton => Page::ButtonTest,
                    Step::ManualDisplay => Page::DisplayTest,
                    Step::ManualAudio => Page::AudioTest,
                    _ => unreachable!(),
                };
                if app.page() == page {
                    self.manual_entered = true;
                    self.manual_ready = true;
                    return;
                }
                if self.manual_entered {
                    let (status, verdict) = match self.manual_decision {
                        Some("passed") => ("passed", "人工选择正常"),
                        Some("failed") => ("failed", "人工选择异常"),
                        Some("skipped") => ("skipped", "人工选择跳过"),
                        _ => ("failed", "离开测试页前未选择正常、异常或跳过"),
                    };
                    self.complete_step_status(status, verdict);
                }
            }
            _ => {}
        }
    }

    fn cancel_action_for(&mut self, app: &App) -> Option<Action> {
        if self.cooldown > 0 {
            self.cooldown -= 1;
            return None;
        }
        let target = if self.cancel_restore == 0 {
            Some((
                Category::Display,
                ItemId::Brightness,
                self.original_brightness,
            ))
        } else if self.cancel_restore == 1 {
            Some((Category::Sound, ItemId::Volume, self.original_volume))
        } else {
            self.finish(Status::Cancelled, "由用户取消，设置已恢复");
            return None;
        };
        let Some((category, item, original)) = target else {
            self.cancel_restore += 1;
            return None;
        };
        let Some(original) = original else {
            self.cancel_restore += 1;
            return None;
        };
        if !self.in_category(app, category, Some(item.clone())) {
            return self.open_category_action(app, category, true);
        }
        let Some(value) = self.slider_value(app) else {
            return Some(Action::B);
        };
        if (value - original).abs() < 0.001 {
            self.cancel_restore += 1;
            self.sub = 0;
            return None;
        }
        Some(if value < original {
            Action::Right
        } else {
            Action::Left
        })
    }
    fn settings_category_action(&mut self, app: &App) -> Option<Action> {
        if app.page() != Page::Settings {
            return self.ensure_settings_action(app);
        }
        let target = Category::ALL[self.category_index];
        if !app.categories().contains(&target) {
            self.log("分类跳过", &format!("{}：当前模式不可见", target.key()));
            if self.category_index + 1 == Category::ALL.len() {
                self.complete_step_status("not_applicable", "当前模式没有全部 21 个设置分类");
            } else {
                self.category_index += 1;
                self.category_entered = false;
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
                } else {
                    Some(Action::A)
                }
            }
            2 if app.keyboard.is_some() => Some(Action::B),
            _ => None,
        }
    }

    fn app_launch_action(&mut self, app: &App) -> Option<Action> {
        if !cfg!(feature = "gizlet-os") {
            self.complete_step_status("not_applicable", "桌面模式没有 Gizlet OS handoff 生命周期");
            return None;
        }
        if app.page() != Page::Home {
            return Some(Action::B);
        }
        let Some(state) = self.state.as_mut() else {
            return None;
        };
        if state.expected_app.is_none() {
            let Some(id) = app.compatibility_home_focused_id() else {
                self.complete_step_status("not_applicable", "没有可启动的已安装应用");
                return None;
            };
            state.expected_app = Some(id);
            let _ = compatibility::save(&self.prefix, state);
            self.log("应用启动", "已记录应用 ID，等待真实 Launcher handoff");
            return Some(Action::Start);
        }
        None
    }

    fn action_for(&mut self, step: Step, app: &App) -> Option<Action> {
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
                    if app.redesign.home_nav_sel < list_pos { Some(Action::Down) } else { Some(Action::A) }
                }
                2 if app.redesign.drawer == Drawer::HomeNav => Some(Action::A),
                3 if app.page() == Page::Home && app.redesign.drawer == Drawer::None => {
                    Some(Action::X)
                }
                4 if app.redesign.drawer != Drawer::None => Some(Action::B),
                _ => None,
            },
            Step::Settings => (app.page() != Page::Settings).then_some(Action::R),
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
            Step::AppLaunch => self.app_launch_action(app),
            Step::DiagnosticsOpen => self.open_diagnostics_action(app),
            Step::ManualButton | Step::ManualDisplay | Step::ManualAudio => {
                if self.manual_entered {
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
                    _ => unreachable!(),
                };
                if app.diagnostics_focus_row().as_ref() == Some(&target) {
                    return Some(Action::A);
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
        if app.focused_item_id() == Some(target) {
            return Some(delta);
        }
        Some(Action::Down)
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
        let step = self
            .step
            .take()
            .map(|s| s.name().to_owned())
            .unwrap_or_else(|| "unknown".into());
        let now = compatibility::timestamp();
        state.steps.push(StepResult {
            name: step.clone(),
            phase: match state.mode {
                Mode::Manual => "manual".into(),
                Mode::Auto => "auto".into(),
                Mode::All if state.step_index < Step::AUTO.len() => "auto".into(),
                Mode::All => "manual".into(),
            },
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
        let _ = compatibility::save(&self.prefix, state);
        self.log(
            "完成",
            &format!(
                "{step}：{detail}；状态={status}；性能：{}",
                self.performance.summary()
            ),
        );
        self.cooldown = 8;
        self.sub = 0;
        self.step_elapsed = 0.0;
        self.cancelled_step = None;
    }

    pub fn interrupt_and_restore(&mut self, app: &mut App, detail: &str) {
        if !self.active() {
            return;
        }
        app.restore_compatibility_settings(self.original_brightness, self.original_volume);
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
            let _ = compatibility::save(&self.prefix, state);
        }
        self.log("中断", &format!("{step}：{detail}"));
        self.cancel_requested = false;
    }

    fn finish(&mut self, status: Status, detail: &str) {
        let cancelled_step = self.cancelled_step.take();
        let Some(state) = self.state.as_mut() else {
            return;
        };
        if let Some(step) = cancelled_step {
            state.steps.push(StepResult {
                name: step,
                phase: "manual".into(),
                status: "cancelled".into(),
                detail: "用户取消，未将人工页面离开视为通过".into(),
                started_at: state.updated_at.clone(),
                ended_at: Some(compatibility::timestamp()),
                duration_ms: (self.step_elapsed.max(0.0) * 1000.0).round() as u64,
                expected: "人工明确选择正常、异常或跳过".into(),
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
        let _ = compatibility::save(&self.prefix, state);
        self.log(
            "结论",
            &format!("{detail}；失败={failed}；未测或不适用={skipped}"),
        );
        self.step = None;
    }

    fn log(&self, kind: &str, detail: &str) {
        if let Some(state) = self.state.as_ref() {
            let _ = compatibility::append_event(
                &self.prefix,
                state,
                &format!("{kind} {}", compatibility::redacted_detail(detail)),
            );
        }
    }
}
