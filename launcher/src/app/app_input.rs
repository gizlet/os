//! State machine for `Page::AppButtonMap` (shared by Profile-wide defaults and
//! per-app overrides).
//!
//! 4-step interaction (all 16 game buttons including `Select` and `Start` can be
//! remapped and reset, with zero chord / timer / `FN` dependency):
//! 1. Browse mode: D-pad / Left Stick navigates among all 16 buttons on the
//!    handheld diagram plus the bottom Reset All button.
//! 2. Press `A` on a button to enter recording mode (`InputdSuspendLease(All)`
//!    suspends Layer 2 so `RawPad` delivers Layer 1 normalized standard physical
//!    buttons directly without nesting).
//! 3. Press any single physical button -> binds immediately, releases the `All`
//!    suspend lease, returns to browse mode, and latches that physical key until
//!    released so it cannot bleed into browse actions.
//! 4. In browse mode: short-press `B` (`< 0.35s` on release) resets the focused
//!    button to default (or pulses the bottom hold-`B` exit ring if already
//!    default); short-press `X` sets it `Unbound` (blocked on `A/B/D-pad` when
//!    editing Profile default so Launcher navigation can never soft-lock); hold
//!    `B` (`TEST_EXIT_SECONDS`) exits back to Settings / App Details.

use crate::app::TEST_EXIT_SECONDS;
use crate::input::{Action, Button, Input, RawPad};
use gizlet_controllers::inputd::{
    AppInputProfile, ButtonBinding, GameButton, InputdSuspendLease, OverrideSuspendMode,
};

/// Maximum `B` press duration treated as a short tap (reset current button)
/// rather than a hold toward exiting the page.
pub const SHORT_B_MAX_SECONDS: f32 = 0.35;
/// Duration to pulse the bottom "Hold B to exit" ring when short-tapping `B`
/// on a button that is already at its default binding.
pub const EXIT_HINT_FLASH_SECONDS: f32 = 0.75;

/// Whether `Page::AppButtonMap` is editing the Profile-wide default or a single app.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum MapScope {
    #[default]
    ProfileDefault,
    App {
        app_id: String,
        title: String,
    },
}

/// Focused target on `Page::AppButtonMap`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MapFocus {
    Button(GameButton),
    ResetAll,
}

impl Default for MapFocus {
    fn default() -> Self {
        MapFocus::Button(GameButton::A)
    }
}

/// Transient feedback banner shown inside the handheld screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MapNotice {
    NavKeyCannotUnbind,
}

/// Outcome returned from stepping `AppButtonMapState`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MapOutcome {
    None,
    Redraw,
    Saved,
    ResetAll,
    Exit,
}

/// Sub-phase of single-key recording so the activation button (even when
/// Profile default maps `A` onto a shoulder/face/trigger button like `R1`)
/// can never self-record on the stale pre-suspend trigger frame or while still
/// physically held on the first post-suspend Layer 1 frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum RecordPhase {
    #[default]
    Idle,
    /// Recording just started in `handle_input` on the current frame; ignore
    /// this frame's stale pre-suspend `RawPad`.
    SkipTriggerFrame,
    /// Wait for a fresh post-suspend Layer 1 `RawPad` with all 16 physical
    /// buttons released before arming recording.
    WaitAllReleased,
    /// Armed: the very next pressed physical button binds immediately.
    Armed,
}

/// Interactive state for `Page::AppButtonMap`.
#[derive(Default)]
pub struct AppButtonMapState {
    pub scope: MapScope,
    pub focus: MapFocus,
    pub recording: bool,
    pub b_hold: f32,
    pub exit_hint_flash: f32,
    pub notice: Option<MapNotice>,
    record_phase: RecordPhase,
    wait_release: bool,
    suspend_lease: Option<InputdSuspendLease>,
}

impl AppButtonMapState {
    pub fn enter(&mut self, scope: MapScope) {
        self.scope = scope;
        self.focus = MapFocus::Button(GameButton::A);
        self.recording = false;
        self.b_hold = 0.0;
        self.exit_hint_flash = 0.0;
        self.notice = None;
        self.record_phase = RecordPhase::Idle;
        self.wait_release = false;
        self.suspend_lease = None;
    }

    pub fn leave(&mut self) {
        self.recording = false;
        self.b_hold = 0.0;
        self.exit_hint_flash = 0.0;
        self.notice = None;
        self.record_phase = RecordPhase::Idle;
        self.wait_release = false;
        self.suspend_lease = None;
    }

    pub fn is_animating(&self) -> bool {
        self.recording || self.wait_release || self.b_hold > 0.0 || self.exit_hint_flash > 0.0
    }

    /// Consumes a frame's `RawPad` to capture any single physical button while
    /// recording and to clear post-record release latches.
    pub fn step_raw_pad(
        &mut self,
        pad: &RawPad,
        unswap_ab: bool,
        profile: &mut AppInputProfile,
    ) -> MapOutcome {
        let now = raw_pad_buttons(pad, unswap_ab);
        let all_released = now.iter().all(|&d| !d);
        let mut outcome = MapOutcome::None;

        if self.recording {
            match self.record_phase {
                RecordPhase::SkipTriggerFrame => {
                    // `pad` on the frame `handle_input` started recording was
                    // sampled before `InputdSuspendLease(All)` switched to pure
                    // Layer 1; wait for the next frame's fresh snapshot.
                    self.record_phase = RecordPhase::WaitAllReleased;
                }
                RecordPhase::WaitAllReleased => {
                    if all_released {
                        self.record_phase = RecordPhase::Armed;
                    }
                }
                RecordPhase::Armed => {
                    if let Some(src_idx) = GameButton::ALL
                        .iter()
                        .enumerate()
                        .find_map(|(i, _)| now[i].then_some(i))
                    {
                        let src_btn = GameButton::ALL[src_idx];
                        if let MapFocus::Button(target) = self.focus {
                            let binding = ButtonBinding::Source(src_btn);
                            if matches!(self.scope, MapScope::ProfileDefault) {
                                profile.set_profile_default_binding(target, binding);
                            } else {
                                profile.set_binding(target, binding);
                            }
                        }
                        self.recording = false;
                        self.record_phase = RecordPhase::Idle;
                        self.suspend_lease = None;
                        self.notice = None;
                        self.wait_release = true;
                        outcome = MapOutcome::Saved;
                    }
                }
                RecordPhase::Idle => {
                    self.record_phase = RecordPhase::WaitAllReleased;
                }
            }
        } else if self.wait_release && all_released {
            self.wait_release = false;
        }

        outcome
    }

    /// Handles browse-mode navigation, entering recording mode (`A`), single-key
    /// reset (short `B`), unbind (`X`), and exit (hold `B` for `TEST_EXIT_SECONDS`).
    pub fn handle_input(
        &mut self,
        input: &Input,
        dt: f32,
        profile: &mut AppInputProfile,
    ) -> MapOutcome {
        let mut changed = false;
        if self.exit_hint_flash > 0.0 {
            self.exit_hint_flash = (self.exit_hint_flash - dt).max(0.0);
            changed = true;
        }

        // Ignore browse actions while recording or while the button that just
        // finished recording is still held down (prevents bleed-through).
        if self.recording || self.wait_release {
            return if changed { MapOutcome::Redraw } else { MapOutcome::None };
        }

        for dir in [Action::Up, Action::Down, Action::Left, Action::Right] {
            if input.pressed(dir) {
                self.notice = None;
                self.move_focus(dir);
                return MapOutcome::Redraw;
            }
        }

        if input.just_pressed(Action::A) {
            self.notice = None;
            match self.focus {
                MapFocus::Button(_) => {
                    self.recording = true;
                    self.record_phase = RecordPhase::SkipTriggerFrame;
                    self.b_hold = 0.0;
                    // Acquire `All` suspend lease so `gizlet-inputd` delivers
                    // pure Layer 1 standard buttons without nesting Layer 2.
                    self.suspend_lease = Some(InputdSuspendLease::acquire(OverrideSuspendMode::All));
                    return MapOutcome::Redraw;
                }
                MapFocus::ResetAll => {
                    return MapOutcome::ResetAll;
                }
            }
        }

        if input.just_pressed(Action::X) {
            if let MapFocus::Button(target) = self.focus {
                if matches!(self.scope, MapScope::ProfileDefault) && target.is_profile_nav_locked() {
                    self.notice = Some(MapNotice::NavKeyCannotUnbind);
                    return MapOutcome::Redraw;
                }
                self.notice = None;
                profile.set_binding(target, ButtonBinding::Unbound);
                return MapOutcome::Saved;
            }
        }

        // `B` short tap (< SHORT_B_MAX_SECONDS on release) resets the selected
        // button; holding `B` for `TEST_EXIT_SECONDS` exits the page cleanly.
        if input.held(Action::B) {
            self.b_hold += dt;
            if self.b_hold >= TEST_EXIT_SECONDS {
                self.b_hold = 0.0;
                return MapOutcome::Exit;
            }
            return MapOutcome::Redraw;
        }

        let short_tap = if self.b_hold > 0.0 {
            let held = self.b_hold;
            self.b_hold = 0.0;
            held < SHORT_B_MAX_SECONDS
        } else {
            input.just_pressed(Action::B)
        };

        if short_tap {
            self.notice = None;
            if let MapFocus::Button(target) = self.focus {
                let reset = if matches!(self.scope, MapScope::ProfileDefault) {
                    profile.reset_profile_default_binding(target)
                } else if profile.binding_of(target) != ButtonBinding::Source(target) {
                    profile.reset_binding(target);
                    true
                } else {
                    false
                };
                if reset {
                    return MapOutcome::Saved;
                }
                self.exit_hint_flash = EXIT_HINT_FLASH_SECONDS;
                return MapOutcome::Redraw;
            }
            self.exit_hint_flash = EXIT_HINT_FLASH_SECONDS;
            return MapOutcome::Redraw;
        }

        if changed { MapOutcome::Redraw } else { MapOutcome::None }
    }

    fn move_focus(&mut self, dir: Action) {
        let (vx, vy) = match dir {
            Action::Up => (0.0f32, -1.0f32),
            Action::Down => (0.0, 1.0),
            Action::Left => (-1.0, 0.0),
            Action::Right => (1.0, 0.0),
            _ => return,
        };
        let (cx, cy) = focus_coords(self.focus);
        let all: [MapFocus; 17] = [
            MapFocus::Button(GameButton::L2),
            MapFocus::Button(GameButton::L1),
            MapFocus::Button(GameButton::R2),
            MapFocus::Button(GameButton::R1),
            MapFocus::Button(GameButton::Up),
            MapFocus::Button(GameButton::Down),
            MapFocus::Button(GameButton::Left),
            MapFocus::Button(GameButton::Right),
            MapFocus::Button(GameButton::L3),
            MapFocus::Button(GameButton::Select),
            MapFocus::Button(GameButton::Start),
            MapFocus::Button(GameButton::R3),
            MapFocus::Button(GameButton::X),
            MapFocus::Button(GameButton::Y),
            MapFocus::Button(GameButton::A),
            MapFocus::Button(GameButton::B),
            MapFocus::ResetAll,
        ];
        let mut best: Option<(f32, MapFocus)> = None;
        for cand in all {
            if cand == self.focus {
                continue;
            }
            let (tx, ty) = focus_coords(cand);
            let dx = tx - cx;
            let dy = ty - cy;
            let along = dx * vx + dy * vy;
            if along <= 1.0 {
                continue;
            }
            let perp = (dx * vy - dy * vx).abs();
            // Favor targets tightly aligned with the pressed direction.
            let score = along + perp * 2.2;
            if best.is_none_or(|(b, _)| score < b) {
                best = Some((score, cand));
            }
        }
        if let Some((_, next)) = best {
            self.focus = next;
        }
    }
}

/// Normalized visual coordinates `(x, y)` matching `ui/test.rs`'s handheld diagram.
fn focus_coords(f: MapFocus) -> (f32, f32) {
    match f {
        MapFocus::Button(GameButton::L2) => (140.0, 20.0),
        MapFocus::Button(GameButton::R2) => (740.0, 20.0),
        MapFocus::Button(GameButton::L1) => (140.0, 60.0),
        MapFocus::Button(GameButton::R1) => (740.0, 60.0),
        MapFocus::Button(GameButton::Up) => (140.0, 140.0),
        MapFocus::Button(GameButton::Left) => (96.0, 184.0),
        MapFocus::Button(GameButton::Right) => (184.0, 184.0),
        MapFocus::Button(GameButton::Down) => (140.0, 228.0),
        MapFocus::Button(GameButton::X) => (740.0, 140.0),
        MapFocus::Button(GameButton::Y) => (692.0, 184.0),
        MapFocus::Button(GameButton::A) => (788.0, 184.0),
        MapFocus::Button(GameButton::B) => (740.0, 228.0),
        MapFocus::Button(GameButton::L3) => (140.0, 326.0),
        MapFocus::Button(GameButton::R3) => (740.0, 326.0),
        MapFocus::Button(GameButton::Select) => (354.0, 354.0),
        MapFocus::Button(GameButton::Start) => (526.0, 354.0),
        MapFocus::ResetAll => (440.0, 446.0),
    }
}

/// Extracts all 16 physical `GameButton` pressed states from a `RawPad`.
/// When `unswap_ab` is true (non-`inputd` desktop mode with local `swap_ab`),
/// restores physical East (`A`) and South (`B`) invariant positions.
pub fn raw_pad_buttons(pad: &RawPad, unswap_ab: bool) -> [bool; 16] {
    let (a, b) = if unswap_ab {
        (pad.down(Button::B), pad.down(Button::A))
    } else {
        (pad.down(Button::A), pad.down(Button::B))
    };
    let l2 = pad.down(Button::L2) || pad.axes[4] > 0.5;
    let r2 = pad.down(Button::R2) || pad.axes[5] > 0.5;
    [
        a,
        b,
        pad.down(Button::X),
        pad.down(Button::Y),
        pad.down(Button::L1),
        pad.down(Button::R1),
        l2,
        r2,
        pad.down(Button::L3),
        pad.down(Button::R3),
        pad.down(Button::Select),
        pad.down(Button::Start),
        pad.down(Button::Up),
        pad.down(Button::Down),
        pad.down(Button::Left),
        pad.down(Button::Right),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(a: Action) -> Input {
        Input { pressed: vec![a], ..Input::default() }
    }

    fn pad_with(btn: Button) -> RawPad {
        let mut p = RawPad::default();
        p.buttons[btn as usize] = true;
        p
    }

    #[test]
    fn four_step_record_all_16_buttons_including_select_start_and_prevent_bleed() {
        let mut st = AppButtonMapState::default();
        st.enter(MapScope::App {
            app_id: "io.gizlet.easyj2me".into(),
            title: "EasyJ2me".into(),
        });
        let mut prof = AppInputProfile::default();

        // Navigate from A to Select via Down -> Left/Left or directly test recording Select & Start.
        st.focus = MapFocus::Button(GameButton::Select);
        assert_eq!(st.handle_input(&press(Action::A), 0.016, &mut prof), MapOutcome::Redraw);
        assert!(st.recording);

        // Same frame's stale pre-suspend RawPad (with A still held) is skipped.
        assert_eq!(st.step_raw_pad(&pad_with(Button::A), false, &mut prof), MapOutcome::None);
        assert!(st.recording);
        // Next frame: user releases A -> recording arms.
        assert_eq!(st.step_raw_pad(&RawPad::default(), false, &mut prof), MapOutcome::None);
        assert!(st.recording);

        // Press physical Start while recording Select -> binds immediately & exits recording.
        let out = st.step_raw_pad(&pad_with(Button::Start), false, &mut prof);
        assert_eq!(out, MapOutcome::Saved);
        assert!(!st.recording);
        assert_eq!(prof.binding_of(GameButton::Select), ButtonBinding::Source(GameButton::Start));

        // While physical Start is still held, browse actions are latched/ignored.
        assert_eq!(st.handle_input(&press(Action::B), 0.016, &mut prof), MapOutcome::None);
        // Once released, short-press B resets Select back to default.
        st.step_raw_pad(&RawPad::default(), false, &mut prof);
        assert_eq!(st.handle_input(&press(Action::B), 0.016, &mut prof), MapOutcome::Saved);
        assert_eq!(prof.binding_of(GameButton::Select), ButtonBinding::Source(GameButton::Select));
    }

    #[test]
    fn recording_with_a_mapped_to_shoulder_waits_for_fresh_release_before_capturing() {
        // Profile default maps A -> R1. Pressing physical R1 triggers Action::A.
        let mut st = AppButtonMapState::default();
        st.enter(MapScope::ProfileDefault);
        let mut prof = AppInputProfile::default();
        prof.set_profile_default_binding(GameButton::A, ButtonBinding::Source(GameButton::R1));

        st.focus = MapFocus::Button(GameButton::Up);
        // Frame 1: Action::A triggered by physical R1; pre-suspend RawPad still shows A=true.
        assert_eq!(st.handle_input(&press(Action::A), 0.016, &mut prof), MapOutcome::Redraw);
        assert!(st.recording);
        assert_eq!(st.step_raw_pad(&pad_with(Button::A), false, &mut prof), MapOutcome::None);
        assert!(st.recording, "stale pre-suspend trigger frame must be ignored");

        // Frame 2: InputdSuspendLease(All) is active; fresh Layer 1 RawPad shows R1 still held!
        assert_eq!(st.step_raw_pad(&pad_with(Button::R1), false, &mut prof), MapOutcome::None);
        assert!(st.recording, "still-held R1 activation button must NOT self-record");
        assert_eq!(prof.binding_of(GameButton::Up), ButtonBinding::Source(GameButton::Up));

        // Frame 3: User releases R1 -> arms recording.
        assert_eq!(st.step_raw_pad(&RawPad::default(), false, &mut prof), MapOutcome::None);
        assert!(st.recording);

        // Frame 4: User presses physical Down -> binds Up -> Down and auto-swaps Down -> Up!
        assert_eq!(st.step_raw_pad(&pad_with(Button::Down), false, &mut prof), MapOutcome::Saved);
        assert!(!st.recording);
        assert_eq!(prof.binding_of(GameButton::Up), ButtonBinding::Source(GameButton::Down));
        assert_eq!(prof.binding_of(GameButton::Down), ButtonBinding::Source(GameButton::Up));
    }

    #[test]
    fn short_b_resets_or_flashes_hint_while_hold_b_exits_without_resetting() {
        let mut st = AppButtonMapState::default();
        st.enter(MapScope::App {
            app_id: "io.gizlet.demo".into(),
            title: "Demo".into(),
        });
        let mut prof = AppInputProfile::default();
        prof.set_binding(GameButton::A, ButtonBinding::Source(GameButton::B));

        // Holding B for TEST_EXIT_SECONDS exits WITHOUT resetting A!
        let hold_b = Input { held: vec![Action::B], ..Input::default() };
        assert_eq!(st.handle_input(&hold_b, 0.5, &mut prof), MapOutcome::Redraw);
        assert_eq!(st.handle_input(&hold_b, TEST_EXIT_SECONDS, &mut prof), MapOutcome::Exit);
        assert_eq!(
            prof.binding_of(GameButton::A),
            ButtonBinding::Source(GameButton::B),
            "long-hold exit must not reset the focused button"
        );

        // Short tap B (< 0.35s) on customized button resets it.
        assert_eq!(st.handle_input(&hold_b, 0.1, &mut prof), MapOutcome::Redraw);
        assert_eq!(st.handle_input(&Input::default(), 0.016, &mut prof), MapOutcome::Saved);
        assert_eq!(prof.binding_of(GameButton::A), ButtonBinding::Source(GameButton::A));

        // Short tap B on an already-default button flashes the exit hint bar.
        assert_eq!(st.handle_input(&press(Action::B), 0.016, &mut prof), MapOutcome::Redraw);
        assert!(st.exit_hint_flash > 0.0);
    }

    #[test]
    fn profile_default_blocks_unbinding_nav_keys_but_allows_l3_and_app_allows_all() {
        let mut st = AppButtonMapState::default();
        st.enter(MapScope::ProfileDefault);
        let mut prof = AppInputProfile::default();

        // Focus is A (nav-locked) -> X blocked with notice.
        assert_eq!(st.handle_input(&press(Action::X), 0.016, &mut prof), MapOutcome::Redraw);
        assert_eq!(st.notice, Some(MapNotice::NavKeyCannotUnbind));
        assert_eq!(prof.binding_of(GameButton::A), ButtonBinding::Source(GameButton::A));

        // L3 is not nav-locked -> X sets Unbound cleanly.
        st.focus = MapFocus::Button(GameButton::L3);
        assert_eq!(st.handle_input(&press(Action::X), 0.016, &mut prof), MapOutcome::Saved);
        assert_eq!(prof.binding_of(GameButton::L3), ButtonBinding::Unbound);

        // In App scope, even A can be set Unbound.
        st.enter(MapScope::App { app_id: "io.gizlet.demo".into(), title: "Demo".into() });
        assert_eq!(st.handle_input(&press(Action::X), 0.016, &mut prof), MapOutcome::Saved);
        assert_eq!(prof.binding_of(GameButton::A), ButtonBinding::Unbound);
    }
}
