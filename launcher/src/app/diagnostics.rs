//! Interactive state for `Settings → System → 硬件诊断` (`Page::Diagnostics`).

use super::{App, Category, Item, Page};
use crate::i18n::T;
use crate::input::{Action, Input};
use crate::system::Request;
use gizlet_launcher::diagnostics::leds::{LedController, LedInfo};
use gizlet_launcher::diagnostics::report::{
    self, HardwareReport, ReportPaths, ReportTab, SavedSnapshot,
};
use gizlet_launcher::diagnostics::{
    probe_system_telemetry, probe_system_telemetry_from, BatteryDetail, BoardModel,
    SystemHwTelemetry, SystemTelemetryPaths, ThermalZoneInfo,
};
use rayui::platform::sound::Sfx;
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread::JoinHandle;

/// Quick-jump destination rows inside `Page::Diagnostics`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagQuickJump {
    GamepadRumbleLed,
    AudioRk817,
    DisplayTest,
    UsbVbusRoute,
}

impl DiagQuickJump {
    pub const ALL: &'static [Self] = &[
        Self::GamepadRumbleLed,
        Self::AudioRk817,
        Self::DisplayTest,
        Self::UsbVbusRoute,
    ];

    pub fn label(self) -> T {
        match self {
            Self::GamepadRumbleLed => T::DiagJumpGamepad,
            Self::AudioRk817 => T::DiagJumpAudio,
            Self::DisplayTest => T::DiagJumpDisplay,
            Self::UsbVbusRoute => T::DiagJumpUsb,
        }
    }
}

/// Interactive row union inside `Page::Diagnostics`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiagnosticsRow {
    CompatibilityTest,
    CompatibilityAuto,
    CompatibilityManual,
    ViewReport,
    ExportSnapshot,
    QuickJump(DiagQuickJump),
    Led(String),
}

/// Holds hardware telemetry, full hardware/sleep report viewer, and reversible LED state.
#[derive(Debug)]
pub struct DiagnosticsState {
    pub active: bool,
    pub focus: usize,
    pub telemetry: Option<SystemHwTelemetry>,
    pub leds: Vec<LedInfo>,
    pub all_leds_on: bool,
    pub last_refresh: f64,
    pub led_root_override: Option<PathBuf>,
    pub telemetry_paths_override: Option<SystemTelemetryPaths>,
    pub report_paths_override: Option<ReportPaths>,
    pub boot_dir_override: Option<PathBuf>,
    pub report_viewer_open: bool,
    pub report_tab: ReportTab,
    pub report_scroll: usize,
    pub report_visible_rows: Cell<usize>,
    pub report: Option<HardwareReport>,
    pub report_loading: bool,
    pub snapshot_saving: bool,
    pub last_snapshot_label: Option<String>,
    led_ctrl: Option<LedController>,
    report_rx: Option<mpsc::Receiver<HardwareReport>>,
    save_rx: Option<mpsc::Receiver<(HardwareReport, Result<SavedSnapshot, String>)>>,
    report_worker: Option<JoinHandle<()>>,
    save_worker: Option<JoinHandle<()>>,
}

impl Default for DiagnosticsState {
    fn default() -> Self {
        Self {
            active: false,
            focus: 0,
            telemetry: None,
            leds: Vec::new(),
            all_leds_on: false,
            last_refresh: f64::NEG_INFINITY,
            led_root_override: None,
            telemetry_paths_override: None,
            report_paths_override: None,
            boot_dir_override: None,
            report_viewer_open: false,
            report_tab: ReportTab::Overview,
            report_scroll: 0,
            report_visible_rows: Cell::new(9),
            report: None,
            report_loading: false,
            snapshot_saving: false,
            last_snapshot_label: None,
            led_ctrl: None,
            report_rx: None,
            save_rx: None,
            report_worker: None,
            save_worker: None,
        }
    }
}

impl Drop for DiagnosticsState {
    fn drop(&mut self) {
        let _ = self.close_and_restore();
        self.join_workers();
    }
}

impl DiagnosticsState {
    #[cfg(test)]
    pub fn set_test_roots(&mut self, led_root: PathBuf, telemetry_paths: SystemTelemetryPaths) {
        self.led_root_override = Some(led_root);
        self.telemetry_paths_override = Some(telemetry_paths);
    }

    #[cfg(test)]
    pub fn set_test_report_roots(&mut self, report_paths: ReportPaths, boot_dir: PathBuf) {
        self.report_paths_override = Some(report_paths);
        self.boot_dir_override = Some(boot_dir);
    }

    pub fn busy(&self) -> bool {
        self.report_loading
            || self.snapshot_saving
            || self.report_worker.is_some()
            || self.save_worker.is_some()
    }

    /// Waits for any in-flight report collection or snapshot export thread so
    /// temporary `GIZLETBOOT` mounts are cleanly unmounted before shutdown.
    pub fn join_workers(&mut self) {
        if let Some(handle) = self.report_worker.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.save_worker.take() {
            let _ = handle.join();
        }
        self.report_rx = None;
        self.save_rx = None;
        self.report_loading = false;
        self.snapshot_saving = false;
    }

    pub fn rows(&self) -> Vec<DiagnosticsRow> {
        let mut rows = vec![
            DiagnosticsRow::CompatibilityTest,
            DiagnosticsRow::CompatibilityAuto,
            DiagnosticsRow::CompatibilityManual,
            DiagnosticsRow::ViewReport,
            DiagnosticsRow::ExportSnapshot,
        ];
        for &jump in DiagQuickJump::ALL {
            rows.push(DiagnosticsRow::QuickJump(jump));
        }
        for led in &self.leds {
            rows.push(DiagnosticsRow::Led(led.name.clone()));
        }
        rows
    }

    pub fn is_led_modified(&self, name: &str) -> bool {
        self.led_ctrl
            .as_ref()
            .is_some_and(|ctrl| ctrl.snapshot_for(name).is_some())
    }

    /// Initializes `LedController` and probes initial telemetry + LED states.
    pub fn open(&mut self, prefix: &Path, simulated: bool, now: f64) {
        if self.active {
            return;
        }
        self.active = true;
        self.all_leds_on = false;
        self.report_viewer_open = false;
        self.report_scroll = 0;
        let ctrl = if let Some(root) = &self.led_root_override {
            LedController::with_root(root.clone())
        } else if simulated && !cfg!(test) {
            let sim_root = ensure_simulated_leds(prefix);
            LedController::with_root(sim_root)
        } else {
            LedController::new()
        };
        self.led_ctrl = Some(ctrl);
        self.refresh(simulated, now);
    }

    /// Restores 100% of modified LED triggers and brightness and closes controller.
    pub fn close_and_restore(&mut self) -> Result<(), String> {
        let res = if let Some(mut ctrl) = self.led_ctrl.take() {
            ctrl.restore_all().map_err(|e| e.to_string())
        } else {
            Ok(())
        };
        self.active = false;
        self.all_leds_on = false;
        self.report_viewer_open = false;
        res
    }

    /// Refreshes lightweight hardware telemetry and `/sys/class/leds/*` state.
    pub fn refresh(&mut self, simulated: bool, now: f64) {
        self.last_refresh = now;
        if let Some(paths) = &self.telemetry_paths_override {
            self.telemetry = Some(probe_system_telemetry_from(paths));
        } else if simulated && !cfg!(test) {
            self.telemetry = Some(simulated_telemetry());
        } else {
            self.telemetry = Some(probe_system_telemetry());
        }

        if let Some(ctrl) = &self.led_ctrl {
            self.leds = ctrl.list().unwrap_or_default();
        }
        let max_focus = self.rows().len().saturating_sub(1);
        if self.focus > max_focus {
            self.focus = max_focus;
        }
    }

    /// Starts collecting the full hardware & sleep report (sync in tests, background thread otherwise).
    pub fn request_report(&mut self, prefix: &Path, simulated: bool) {
        if let Some(paths) = self.report_paths_override.clone() {
            self.report = Some(report::collect_from(&paths));
            self.report_loading = false;
            self.report_rx = None;
            return;
        }
        if simulated && !cfg!(test) {
            self.report = Some(report::simulated_report());
            self.report_loading = false;
            self.report_rx = None;
            return;
        }
        if cfg!(test) {
            self.report = Some(report::collect_live(prefix));
            self.report_loading = false;
            self.report_rx = None;
            return;
        }
        if self.report_loading {
            return;
        }
        if let Some(prev) = self.report_worker.take() {
            let _ = prev.join();
        }
        self.report_loading = true;
        let prefix = prefix.to_path_buf();
        let (tx, rx) = mpsc::channel();
        self.report_rx = Some(rx);
        self.report_worker = Some(std::thread::spawn(move || {
            let _ = tx.send(report::collect_live(&prefix));
        }));
    }

    /// Collects a fresh full report and saves it to `/data/device/diagnostics/` and `GIZLETBOOT/diagnostics/`.
    pub fn request_export(
        &mut self,
        prefix: &Path,
        simulated: bool,
    ) -> Option<Result<SavedSnapshot, String>> {
        if let Some(paths) = self.report_paths_override.clone() {
            let rep = report::collect_from(&paths);
            let res = report::save_snapshot(&rep, prefix, self.boot_dir_override.as_deref())
                .map_err(|e| e.to_string());
            self.report = Some(rep);
            self.snapshot_saving = false;
            return Some(res);
        }
        if cfg!(test) {
            let rep = if simulated {
                report::simulated_report()
            } else {
                report::collect_live(prefix)
            };
            let res = report::save_snapshot(&rep, prefix, self.boot_dir_override.as_deref())
                .map_err(|e| e.to_string());
            self.report = Some(rep);
            self.snapshot_saving = false;
            return Some(res);
        }
        if self.snapshot_saving {
            return None;
        }
        if let Some(prev) = self.save_worker.take() {
            let _ = prev.join();
        }
        self.snapshot_saving = true;
        let prefix = prefix.to_path_buf();
        let boot_override = self.boot_dir_override.clone();
        let (tx, rx) = mpsc::channel();
        self.save_rx = Some(rx);
        self.save_worker = Some(std::thread::spawn(move || {
            let rep = if simulated {
                report::simulated_report()
            } else {
                report::collect_live(&prefix)
            };
            let res = report::save_snapshot(&rep, &prefix, boot_override.as_deref())
                .map_err(|e| e.to_string());
            let _ = tx.send((rep, res));
        }));
        None
    }

    /// Polls background report/export workers. Returns `(changed, completed_save)`.
    pub fn poll_workers(&mut self) -> (bool, Option<Result<SavedSnapshot, String>>) {
        let mut changed = false;
        let mut completed_save = None;
        if let Some(rx) = &self.report_rx {
            match rx.try_recv() {
                Ok(rep) => {
                    self.report = Some(rep);
                    self.report_loading = false;
                    self.report_rx = None;
                    if let Some(h) = self.report_worker.take() {
                        let _ = h.join();
                    }
                    changed = true;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.report_loading = false;
                    self.report_rx = None;
                    if let Some(h) = self.report_worker.take() {
                        let _ = h.join();
                    }
                    changed = true;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if let Some(rx) = &self.save_rx {
            match rx.try_recv() {
                Ok((rep, res)) => {
                    self.report = Some(rep);
                    self.snapshot_saving = false;
                    self.save_rx = None;
                    if let Some(h) = self.save_worker.take() {
                        let _ = h.join();
                    }
                    completed_save = Some(res);
                    changed = true;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.snapshot_saving = false;
                    self.save_rx = None;
                    if let Some(h) = self.save_worker.take() {
                        let _ = h.join();
                    }
                    changed = true;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        (changed, completed_save)
    }

    /// Toggles one LED between on (`max_brightness`) and off (`0`).
    pub fn toggle_led(&mut self, name: &str) -> Result<(), String> {
        let Some(ctrl) = &mut self.led_ctrl else {
            return Ok(());
        };
        let currently_on = self
            .leds
            .iter()
            .find(|l| l.name == name)
            .is_some_and(|l| l.brightness > 0);
        if currently_on {
            ctrl.test_off(name).map_err(|e| e.to_string())?;
        } else {
            ctrl.test_on(name).map_err(|e| e.to_string())?;
        }
        self.leds = ctrl.list().unwrap_or_default();
        Ok(())
    }

    /// Tests all LEDs on or off (`X`).
    pub fn toggle_all_leds(&mut self) -> Result<(), String> {
        let Some(ctrl) = &mut self.led_ctrl else {
            return Ok(());
        };
        let target_on = !self.all_leds_on;
        ctrl.set_all_test(target_on).map_err(|e| e.to_string())?;
        self.all_leds_on = target_on;
        self.leds = ctrl.list().unwrap_or_default();
        Ok(())
    }

    /// Restores every modified LED back to its original trigger and brightness (`Y`).
    pub fn restore_leds(&mut self) -> Result<(), String> {
        let Some(ctrl) = &mut self.led_ctrl else {
            return Ok(());
        };
        ctrl.restore_all().map_err(|e| e.to_string())?;
        self.all_leds_on = false;
        self.leds = ctrl.list().unwrap_or_default();
        Ok(())
    }
}

fn ensure_simulated_leds(prefix: &Path) -> PathBuf {
    let dir = prefix.join("device/diagnostics/.sim-leds");
    let entries = [
        (
            "blue:status",
            "0",
            "255",
            "none timer [heartbeat] default-on",
        ),
        ("red:charging", "1", "1", "none [battery-charging]"),
        ("green:gamepad", "0", "255", "[none] default-on"),
    ];
    for (name, bright, max_b, trig) in entries {
        let led_dir = dir.join(name);
        if !led_dir.exists() && std::fs::create_dir_all(&led_dir).is_ok() {
            let _ = std::fs::write(led_dir.join("brightness"), format!("{bright}\n"));
            let _ = std::fs::write(led_dir.join("max_brightness"), format!("{max_b}\n"));
            let _ = std::fs::write(led_dir.join("trigger"), format!("{trig}\n"));
        }
    }
    dir
}

fn simulated_telemetry() -> SystemHwTelemetry {
    SystemHwTelemetry {
        board: BoardModel::R36Max2,
        model_raw: Some("R36MAX2 (1024x768)".into()),
        compatible: vec!["gameconsole,r36max-1024".into(), "rockchip,rk3326".into()],
        kernel: "Linux 6.12.0-r36".into(),
        cpu_freqs_mhz: vec![1296, 1296, 1296, 1296],
        thermals: vec![
            ThermalZoneInfo {
                name: "soc-thermal".into(),
                temp_c: 41.2,
            },
            ThermalZoneInfo {
                name: "gpu-thermal".into(),
                temp_c: 39.8,
            },
        ],
        battery: Some(BatteryDetail {
            capacity_pct: 82,
            status: "Discharging".into(),
            voltage_mv: Some(3980),
            current_ma: Some(-390),
            power_mw: Some(1552),
        }),
    }
}

pub fn report_tab_label(tab: ReportTab) -> T {
    match tab {
        ReportTab::Overview => T::DiagTabOverview,
        ReportTab::Sleep => T::DiagTabSleep,
        ReportTab::Hardware => T::DiagTabHardware,
        ReportTab::Boot => T::DiagTabBoot,
    }
}

impl App {
    pub(crate) fn open_diagnostics(&mut self) {
        self.diagnostics.focus = 0;
        self.push(Page::Diagnostics);
        let simulated = self.snapshot.as_ref().is_some_and(|s| s.simulated);
        self.diagnostics.open(&self.prefix, simulated, self.time);
        self.revision += 1;
    }

    pub(crate) fn sync_diagnostics(&mut self) {
        let on_page = self.page() == Page::Diagnostics;
        let simulated = self.snapshot.as_ref().is_some_and(|s| s.simulated);
        let (changed, saved) = self.diagnostics.poll_workers();
        if changed {
            self.revision += 1;
        }
        if let Some(res) = saved {
            self.finish_diagnostics_export(res);
        }
        if on_page {
            if !self.diagnostics.active {
                self.diagnostics.open(&self.prefix, simulated, self.time);
                self.revision += 1;
            } else if !self.diagnostics.report_viewer_open
                && self.time - self.diagnostics.last_refresh >= 1.0
            {
                self.diagnostics.refresh(simulated, self.time);
                self.revision += 1;
            }
        } else if self.diagnostics.active {
            if let Err(err) = self.diagnostics.close_and_restore() {
                self.toast(T::Failed.fmt(self.lang(), &[&err]));
            }
        }
    }

    fn finish_diagnostics_export(&mut self, res: Result<SavedSnapshot, String>) {
        match res {
            Ok(saved) => {
                let label = saved
                    .boot_path
                    .as_ref()
                    .unwrap_or(&saved.data_path)
                    .display()
                    .to_string();
                self.diagnostics.last_snapshot_label = Some(label.clone());
                self.toast(T::DiagReportSaved.fmt(self.lang(), &[&label]));
                self.ui_sound(Sfx::Confirm);
            }
            Err(err) => {
                self.toast(T::Failed.fmt(self.lang(), &[&err]));
            }
        }
    }

    fn start_compatibility_test(
        &mut self,
        mode: gizlet_launcher::compatibility::Mode,
    ) -> Result<(), String> {
        self.diagnostics.close_and_restore()?;
        gizlet_launcher::compatibility::request(mode)
            .map_err(|error| format!("cannot start compatibility test: {error}"))
    }

    fn trigger_diagnostics_export(&mut self) {
        let simulated = self.snapshot.as_ref().is_some_and(|s| s.simulated);
        if let Some(immediate) = self.diagnostics.request_export(&self.prefix, simulated) {
            self.finish_diagnostics_export(immediate);
        } else {
            self.toast(self.t(T::DiagReportSaving));
            self.ui_sound(Sfx::Confirm);
        }
    }

    pub(crate) fn diagnostics_input(&mut self, input: &Input) {
        if input.pressed.is_empty() {
            return;
        }
        self.revision += 1;

        if self.diagnostics.report_viewer_open {
            self.diagnostics_report_input(input);
            return;
        }

        let rows = self.diagnostics.rows();
        let len = rows.len().max(1);

        for &a in &input.pressed {
            match a {
                Action::Up => {
                    self.diagnostics.focus = (self.diagnostics.focus + len - 1) % len;
                }
                Action::Down => {
                    self.diagnostics.focus = (self.diagnostics.focus + 1) % len;
                }
                Action::A => {
                    let Some(row) = rows.get(self.diagnostics.focus).cloned() else {
                        continue;
                    };
                    match row {
                        DiagnosticsRow::CompatibilityTest
                        | DiagnosticsRow::CompatibilityAuto
                        | DiagnosticsRow::CompatibilityManual => {
                            let mode = match row {
                                DiagnosticsRow::CompatibilityTest => {
                                    gizlet_launcher::compatibility::Mode::All
                                }
                                DiagnosticsRow::CompatibilityAuto => {
                                    gizlet_launcher::compatibility::Mode::Auto
                                }
                                DiagnosticsRow::CompatibilityManual => {
                                    gizlet_launcher::compatibility::Mode::Manual
                                }
                                _ => unreachable!(),
                            };
                            if let Err(error) = self.start_compatibility_test(mode) {
                                self.toast(T::Failed.fmt(self.lang(), &[&error]));
                            } else {
                                let message = match mode {
                                    gizlet_launcher::compatibility::Mode::All => {
                                        T::DiagCompatibilityStart
                                    }
                                    gizlet_launcher::compatibility::Mode::Auto => {
                                        T::DiagCompatibilityAuto
                                    }
                                    gizlet_launcher::compatibility::Mode::Manual => {
                                        T::DiagCompatibilityManual
                                    }
                                };
                                self.toast(self.t(message));
                                self.ui_sound(Sfx::Confirm);
                            }
                        }
                        DiagnosticsRow::ViewReport => {
                            let simulated = self.snapshot.as_ref().is_some_and(|s| s.simulated);
                            self.diagnostics.report_viewer_open = true;
                            self.diagnostics.report_tab = ReportTab::Overview;
                            self.diagnostics.report_scroll = 0;
                            self.diagnostics.request_report(&self.prefix, simulated);
                            self.ui_sound(Sfx::Confirm);
                            return;
                        }
                        DiagnosticsRow::ExportSnapshot => {
                            self.trigger_diagnostics_export();
                            return;
                        }
                        DiagnosticsRow::QuickJump(jump) => {
                            self.activate_diagnostics_jump(jump);
                            return;
                        }
                        DiagnosticsRow::Led(name) => {
                            if let Err(err) = self.diagnostics.toggle_led(&name) {
                                self.toast(T::Failed.fmt(self.lang(), &[&err]));
                            }
                            self.ui_sound(Sfx::Confirm);
                        }
                    }
                }
                Action::X => {
                    if let Err(err) = self.diagnostics.toggle_all_leds() {
                        self.toast(T::Failed.fmt(self.lang(), &[&err]));
                    } else {
                        self.ui_sound(Sfx::Confirm);
                    }
                }
                Action::Y => {
                    if let Err(err) = self.diagnostics.restore_leds() {
                        self.toast(T::Failed.fmt(self.lang(), &[&err]));
                    } else {
                        self.toast(self.t(T::DiagLedsRestored));
                        self.ui_sound(Sfx::Confirm);
                    }
                }
                Action::B => {
                    if let Err(err) = self.diagnostics.close_and_restore() {
                        self.toast(T::Failed.fmt(self.lang(), &[&err]));
                    }
                    self.pages.pop();
                    return;
                }
                _ => {}
            }
        }
    }

    fn diagnostics_report_input(&mut self, input: &Input) {
        let total_lines = self
            .diagnostics
            .report
            .as_ref()
            .map(|r| r.tab_lines(self.diagnostics.report_tab).len())
            .unwrap_or(0);
        let visible = self.diagnostics.report_visible_rows.get().max(1);
        let max_scroll = total_lines.saturating_sub(visible);
        self.diagnostics.report_scroll = self.diagnostics.report_scroll.min(max_scroll);
        let tab_idx = ReportTab::ALL
            .iter()
            .position(|&t| t == self.diagnostics.report_tab)
            .unwrap_or(0);
        let tab_count = ReportTab::ALL.len();

        for &a in &input.pressed {
            match a {
                Action::L | Action::Left => {
                    self.diagnostics.report_tab =
                        ReportTab::ALL[(tab_idx + tab_count - 1) % tab_count];
                    self.diagnostics.report_scroll = 0;
                    self.ui_sound(Sfx::Move);
                }
                Action::R | Action::Right => {
                    self.diagnostics.report_tab = ReportTab::ALL[(tab_idx + 1) % tab_count];
                    self.diagnostics.report_scroll = 0;
                    self.ui_sound(Sfx::Move);
                }
                Action::Up => {
                    self.diagnostics.report_scroll =
                        self.diagnostics.report_scroll.saturating_sub(1);
                }
                Action::Down => {
                    self.diagnostics.report_scroll =
                        (self.diagnostics.report_scroll + 1).min(max_scroll);
                }
                Action::L2 => {
                    self.diagnostics.report_scroll =
                        self.diagnostics.report_scroll.saturating_sub(6);
                }
                Action::R2 => {
                    self.diagnostics.report_scroll =
                        (self.diagnostics.report_scroll + 6).min(max_scroll);
                }
                Action::Y => {
                    let simulated = self.snapshot.as_ref().is_some_and(|s| s.simulated);
                    self.diagnostics.request_report(&self.prefix, simulated);
                    self.ui_sound(Sfx::Confirm);
                }
                Action::X => {
                    self.trigger_diagnostics_export();
                }
                Action::B => {
                    self.diagnostics.report_viewer_open = false;
                    self.diagnostics.report_scroll = 0;
                    return;
                }
                _ => {}
            }
        }
    }

    fn activate_diagnostics_jump(&mut self, jump: DiagQuickJump) {
        // Restore any modified system LEDs before entering another diagnostic page.
        if let Err(err) = self.diagnostics.close_and_restore() {
            self.toast(T::Failed.fmt(self.lang(), &[&err]));
        }
        match jump {
            DiagQuickJump::GamepadRumbleLed => {
                self.ui_sound(Sfx::Confirm);
                self.push(Page::ButtonTest);
            }
            DiagQuickJump::AudioRk817 => {
                self.open_audio_test();
            }
            DiagQuickJump::DisplayTest => {
                self.ui_sound(Sfx::Confirm);
                self.display_test.reset();
                self.push(Page::DisplayTest);
            }
            DiagQuickJump::UsbVbusRoute => {
                self.ui_sound(Sfx::Confirm);
                if self.page() == Page::Diagnostics {
                    self.pages.pop();
                }
                if self.page() != Page::Settings {
                    self.push(Page::Settings);
                }
                let usb_cat = self
                    .categories()
                    .iter()
                    .position(|c| *c == Category::Usb)
                    .unwrap_or(0);
                self.focus.category = usb_cat;
                self.focus.in_content = true;
                self.settings_cat_settled_at = None;
                self.focus.item = self
                    .settings_items(Category::Usb)
                    .iter()
                    .position(Item::focusable)
                    .unwrap_or(0);
                self.system.send(Request::Refresh);
            }
        }
    }
}
