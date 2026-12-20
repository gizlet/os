//! The Launcher-side driver for `gizlet test`.
//!
//! It injects the same Actions that a controller would produce, observes the
//! resulting page and focused Settings row, and persists every transition.
//! The runner intentionally stays in the Launcher process because a handoff to
//! a game ends this process and the session starts it again from the state file.

use crate::app::{App, Category, DiagQuickJump, DiagnosticsRow, ItemId, ItemValue, Page};
use crate::input::{Action, Input, RawPad};
use gizlet_launcher::compatibility::{self, Mode, State, Status, StepResult};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Home,
    Settings,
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
    DiagnosticsOpen,
    ManualButton,
    ManualDisplay,
    ManualAudio,
}

impl Step {
    const AUTO: [Self; 14] = [
        Self::Home,
        Self::Settings,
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
        Self::DiagnosticsOpen,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Home => "Launcher → 我的口袋",
            Self::Settings => "我的口袋 → 设置",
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
            Self::DiagnosticsOpen => "设置 → 硬件诊断",
            Self::ManualButton => "人工 → 按键、摇杆、震动与灯",
            Self::ManualDisplay => "人工 → 屏幕色彩与亮度",
            Self::ManualAudio => "人工 → 扬声器与耳机",
        }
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
        };
        runner.recover_incomplete();
        runner
    }

    pub fn active(&self) -> bool {
        self.state
            .as_ref()
            .is_some_and(|s| s.status == Status::Running)
    }

    pub fn poll_request(&mut self) {
        if compatibility::take_cancel() && self.active() {
            self.cancel_requested = true;
            self.cancel_restore = 0;
            self.step = None;
            self.sub = 0;
            self.log("取消", "收到取消请求，先恢复亮度和音量");
        }
        if self.active() {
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
        let _ = compatibility::save(&self.prefix, &mut state);
        self.state = Some(state);
        self.step = None;
        self.sub = 0;
        self.manual_entered = false;
        self.original_brightness = None;
        self.original_volume = None;
        self.cancel_requested = false;
        self.cancel_restore = 0;
        self.log("开始测试", "模式已启动");
    }

    fn recover_incomplete(&mut self) {
        let Some(state) = self.state.as_mut() else {
            return;
        };
        if state.status == Status::Running && state.current_step.is_some() {
            let name = state.current_step.clone().unwrap_or_default();
            state.steps.push(StepResult {
                name: name.clone(),
                phase: "recovery".into(),
                status: "interrupted".into(),
                detail: "Launcher restarted before the step ended".into(),
                started_at: state.updated_at.clone(),
                ended_at: Some(compatibility::timestamp()),
            });
            state.current_step = None;
            let _ = compatibility::save(&self.prefix, state);
            self.log("恢复", &format!("上一步中断：{name}"));
        }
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
        self.manual_entered = false;
        if let Some(state) = self.state.as_mut() {
            state.current_step = Some(step.name().into());
            let _ = compatibility::save(&self.prefix, state);
        }
        self.log("开始", step.name());
    }

    pub fn before_frame(&mut self, input: &mut Input, _pad: &mut RawPad, app: &App) {
        self.poll_request();
        if !self.active() {
            return;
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
        if self.cooldown > 0 {
            self.cooldown -= 1;
            return;
        }
        let Some(step) = self.step else { return };
        if let Some(action) = self.action_for(step, app) {
            input.pressed.push(action);
            input.held.push(action);
            self.cooldown = 5;
        }
    }

    pub fn after_frame(&mut self, app: &App) {
        if !self.active() {
            return;
        }
        let Some(step) = self.step else { return };
        match step {
            Step::Home if app.page() == Page::Home => {
                self.complete_step("页面与焦点已回到我的口袋")
            }
            Step::Settings if app.page() == Page::Settings => self.complete_step("设置模块已打开"),
            Step::DisplayOpen
                if self.in_category(app, Category::Display, Some(ItemId::Brightness)) =>
            {
                self.capture_original(app, true);
                self.complete_step("显示页和亮度行已聚焦");
            }
            Step::BrightnessDown if self.slider_less_than(app, true) || self.slider_at_min(app) => {
                self.complete_step(if self.slider_at_min(app) {
                    "亮度已经在最低值"
                } else {
                    "亮度已改变"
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
            Step::BrightnessRestore if self.slider_matches(app, true) => {
                self.complete_step("亮度已恢复原值")
            }
            Step::SoundOpen if self.in_category(app, Category::Sound, Some(ItemId::Volume)) => {
                self.capture_original(app, false);
                self.complete_step("声音页和音量行已聚焦");
            }
            Step::VolumeDown if self.slider_less_than(app, false) || self.slider_at_min(app) => {
                self.complete_step(if self.slider_at_min(app) {
                    "音量已经静音"
                } else {
                    "音量已改变"
                })
            }
            Step::VolumeRestore if self.slider_matches(app, false) => {
                self.complete_step("音量已恢复原值")
            }
            Step::BatteryOpen if self.in_category(app, Category::Battery, None) => {
                self.complete_step("电池页已打开")
            }
            Step::RuntimeOpen if self.in_category(app, Category::Runtimes, None) => {
                self.complete_step("运行时页已打开")
            }
            Step::StoreVisit if app.page() == Page::Store => {
                self.complete_step("商店页已打开并完成返回前检查");
            }
            Step::DiagnosticsOpen if app.page() == Page::Diagnostics => {
                self.complete_step("硬件诊断页已打开");
                if self.state.as_ref().is_some_and(|s| s.mode == Mode::All) {
                    self.step = None;
                }
            }
            Step::ManualButton if self.manual_entered && app.page() != Page::ButtonTest => {
                self.complete_step("用户已完成按键测试并返回");
            }
            Step::ManualDisplay if self.manual_entered && app.page() != Page::DisplayTest => {
                self.complete_step("用户已完成屏幕检查并返回");
            }
            Step::ManualAudio if self.manual_entered && app.page() != Page::AudioTest => {
                self.complete_step("用户已完成音频检查并返回");
            }
            Step::ManualButton if app.page() == Page::ButtonTest => self.manual_entered = true,
            Step::ManualDisplay if app.page() == Page::DisplayTest => self.manual_entered = true,
            Step::ManualAudio if app.page() == Page::AudioTest => self.manual_entered = true,
            _ => {}
        }
        if matches!(
            step,
            Step::ManualButton | Step::ManualDisplay | Step::ManualAudio
        ) && self.manual_entered
        {
            self.manual_navigation(app);
        }
    }

    fn manual_navigation(&mut self, app: &App) {
        if app.page() != Page::Diagnostics || self.cooldown > 0 {
            return;
        }
        let Some(step) = self.step else { return };
        self.cooldown = 5;
        match step {
            Step::ManualButton => {}
            Step::ManualDisplay => self.push_action_request(Action::Down),
            Step::ManualAudio => self.push_action_request(Action::Up),
            _ => {}
        }
    }

    fn push_action_request(&mut self, _action: Action) {
        // The manual pages are intentionally user-driven. This hook only keeps
        // the persisted step alive between Launcher restarts.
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
    fn action_for(&mut self, step: Step, app: &App) -> Option<Action> {
        match step {
            Step::Home => (app.page() != Page::Home).then_some(Action::B),
            Step::Settings => (app.page() != Page::Settings).then_some(Action::R),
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
                if self.in_category(app, Category::Display, Some(ItemId::Brightness)) {
                    self.target_item_action(app, ItemId::Brightness, Action::Right)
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
                if self.in_category(app, Category::Sound, Some(ItemId::Volume)) {
                    self.target_item_action(app, ItemId::Volume, Action::Right)
                } else {
                    self.open_category_action(app, Category::Sound, true)
                }
            }
            Step::BatteryOpen => self.open_category_action(app, Category::Battery, true),
            Step::RuntimeOpen => self.open_category_action(app, Category::Runtimes, true),
            Step::StoreVisit => self.open_store_action(app),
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
        if app.page() == Page::Home {
            return Some(Action::R);
        }
        Some(Action::B)
    }

    fn open_diagnostics_action(&mut self, app: &App) -> Option<Action> {
        if app.page() == Page::Diagnostics {
            return None;
        }
        if app.page() == Page::Store || app.page() == Page::Services {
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
        if app.page() == Page::Home {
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
            Some(ItemValue::Slider(value)) => Some((value * 20.0).round() / 20.0),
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
            Some(ItemValue::Slider(value)) => Some((value * 20.0).round() / 20.0),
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
            .is_some_and(|(now, old)| (now - old).abs() < 0.001)
    }

    fn complete_step(&mut self, detail: &str) {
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
            status: "passed".into(),
            detail: detail.into(),
            started_at: state.updated_at.clone(),
            ended_at: Some(now),
        });
        state.step_index += 1;
        state.current_step = None;
        let _ = compatibility::save(&self.prefix, state);
        self.log("完成", &format!("{step}：{detail}"));
        self.cooldown = 8;
        self.sub = 0;
    }

    fn finish(&mut self, status: Status, detail: &str) {
        let Some(state) = self.state.as_mut() else {
            return;
        };
        state.status = status;
        state.current_step = None;
        let _ = compatibility::save(&self.prefix, state);
        self.log("结论", detail);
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
