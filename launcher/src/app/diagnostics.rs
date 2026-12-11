//! Interactive state for `Settings → System → 硬件诊断` (`Page::Diagnostics`).

use super::{App, Category, Item, Page};
use crate::i18n::T;
use crate::input::{Action, Input};
use crate::system::Request;
use gizlet_launcher::diagnostics::leds::{LedController, LedInfo};
use gizlet_launcher::diagnostics::{
    probe_system_telemetry, probe_system_telemetry_from, BatteryDetail, BoardModel,
    SystemHwTelemetry, SystemTelemetryPaths, ThermalZoneInfo,
};
use rayui::platform::sound::Sfx;
use std::path::{Path, PathBuf};

/// Quick-jump destination rows at the top of `Page::Diagnostics`.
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
    QuickJump(DiagQuickJump),
    Led(String),
}

/// Holds hardware telemetry and reversible LED control state for `Page::Diagnostics`.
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
    led_ctrl: Option<LedController>,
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
            led_ctrl: None,
        }
    }
}

impl Drop for DiagnosticsState {
    fn drop(&mut self) {
        let _ = self.close_and_restore();
    }
}

impl DiagnosticsState {
    #[cfg(test)]
    pub fn set_test_roots(&mut self, led_root: PathBuf, telemetry_paths: SystemTelemetryPaths) {
        self.led_root_override = Some(led_root);
        self.telemetry_paths_override = Some(telemetry_paths);
    }

    pub fn rows(&self) -> Vec<DiagnosticsRow> {
        let mut rows: Vec<DiagnosticsRow> = DiagQuickJump::ALL
            .iter()
            .copied()
            .map(DiagnosticsRow::QuickJump)
            .collect();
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
        res
    }

    /// Refreshes hardware telemetry and `/sys/class/leds/*` state.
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
        if on_page {
            if !self.diagnostics.active {
                self.diagnostics.open(&self.prefix, simulated, self.time);
                self.revision += 1;
            } else if self.time - self.diagnostics.last_refresh >= 1.0 {
                self.diagnostics.refresh(simulated, self.time);
                self.revision += 1;
            }
        } else if self.diagnostics.active {
            if let Err(err) = self.diagnostics.close_and_restore() {
                self.toast(T::Failed.fmt(self.lang(), &[&err]));
            }
        }
    }

    pub(crate) fn diagnostics_input(&mut self, input: &Input) {
        if input.pressed.is_empty() {
            return;
        }
        let rows = self.diagnostics.rows();
        let len = rows.len().max(1);
        self.revision += 1;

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
