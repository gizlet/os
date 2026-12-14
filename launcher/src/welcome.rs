//! Pure state machine for the first-boot 3D language carousel and localized
//! welcome animation (`Page::Welcome`). Drawing lives in `ui/welcome.rs`.

use crate::input::{Action, Input};
use crate::welcome_audio::WelcomeCue;
use gizlet_launcher::settings::{Language, LanguageMeta};

/// Total duration of the localized welcome animation after pressing `A` on a language.
pub const WELCOME_ANIM_SECONDS: f64 = 2.94;
/// Delay after confirming before the 5-note Major-9th welcome chime rings out.
pub const WELCOME_CHIME_DELAY: f64 = 0.22;
/// Earliest moment the user may press `A` to skip straight to Home during the welcome animation.
pub const WELCOME_SKIP_AFTER: f64 = 1.00;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WelcomeMove {
    Moved { delta: i32, next: usize },
    Edge(i32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WelcomeStage {
    /// First screen on a fresh card: 3D Cover Flow language carousel.
    Picker,
    /// Grand GPU welcome animation played strictly in the user's chosen language.
    Welcome { started: f64, chime_played: bool, chosen: Language },
}

pub struct WelcomeState {
    pub stage: WelcomeStage,
    pub selected: usize,
    pub born: f64,
    pub focus_changed_at: f64,
    pending_moves: Vec<WelcomeMove>,
    pending_cues: Vec<WelcomeCue>,
    pending_rumble: bool,
    pub finished: bool,
}

impl WelcomeState {
    pub fn new(now: f64) -> Self {
        Self {
            stage: WelcomeStage::Picker,
            selected: 0,
            born: now,
            focus_changed_at: now,
            pending_moves: Vec::new(),
            pending_cues: Vec::new(),
            pending_rumble: false,
            finished: false,
        }
    }

    pub fn languages() -> &'static [Language] {
        Language::CONCRETE
    }

    pub fn wraps() -> bool {
        Self::languages().len() >= 4
    }

    pub fn focused_lang(&self) -> Language {
        let langs = Self::languages();
        langs[self.selected.min(langs.len().saturating_sub(1))]
    }

    pub fn focused_meta(&self) -> LanguageMeta {
        match self.stage {
            WelcomeStage::Picker => self.focused_lang().meta(),
            WelcomeStage::Welcome { chosen, .. } => chosen.meta(),
        }
    }

    pub fn take_moves(&mut self) -> Vec<WelcomeMove> {
        std::mem::take(&mut self.pending_moves)
    }

    pub fn take_cues(&mut self) -> Vec<WelcomeCue> {
        std::mem::take(&mut self.pending_cues)
    }

    pub fn take_rumble(&mut self) -> bool {
        std::mem::take(&mut self.pending_rumble)
    }

    /// Processes gamepad/keyboard input. Returns `Some(chosen)` on the exact frame
    /// the user confirms a language so `App` persists it immediately.
    pub fn handle_input(&mut self, input: &Input, now: f64) -> Option<Language> {
        let any_pressed = |actions: &[Action]| actions.iter().any(|&a| input.pressed(a));
        match self.stage {
            WelcomeStage::Picker => {
                if any_pressed(&[Action::Left, Action::Up]) {
                    self.step(-1, now);
                } else if any_pressed(&[Action::Right, Action::Down]) {
                    self.step(1, now);
                } else if input.pressed(Action::L) {
                    let jump = if Self::wraps() { -2 } else { -1 };
                    self.step(jump, now);
                } else if input.pressed(Action::R) {
                    let jump = if Self::wraps() { 2 } else { 1 };
                    self.step(jump, now);
                } else if any_pressed(&[Action::A, Action::Start]) {
                    let chosen = self.focused_lang();
                    self.stage = WelcomeStage::Welcome { started: now, chime_played: false, chosen };
                    self.pending_cues.push(WelcomeCue::ConfirmSpark);
                    self.pending_rumble = true;
                    return Some(chosen);
                }
                None
            }
            WelcomeStage::Welcome { started, .. } => {
                if now - started >= WELCOME_SKIP_AFTER && any_pressed(&[Action::A, Action::Start]) {
                    self.finished = true;
                }
                None
            }
        }
    }

    /// Advances timers during the welcome animation; sets `self.finished` once complete.
    pub fn tick(&mut self, now: f64) {
        if let WelcomeStage::Welcome { started, chime_played, .. } = &mut self.stage {
            let elapsed = (now - *started).max(0.0);
            if !*chime_played && elapsed >= WELCOME_CHIME_DELAY {
                *chime_played = true;
                self.pending_cues.push(WelcomeCue::WelcomeChime);
            }
            if elapsed >= WELCOME_ANIM_SECONDS {
                self.finished = true;
            }
        }
    }

    fn step(&mut self, delta: i32, now: f64) {
        let count = Self::languages().len();
        if count == 0 || delta == 0 {
            return;
        }
        if Self::wraps() {
            let n = count as i32;
            let next = (self.selected as i32 + delta).rem_euclid(n) as usize;
            self.selected = next;
            self.focus_changed_at = now;
            self.pending_moves.push(WelcomeMove::Moved { delta, next });
            self.pending_cues.push(WelcomeCue::Focus(next));
        } else {
            let raw = self.selected as i32 + delta;
            if raw < 0 || raw >= count as i32 {
                self.pending_moves.push(WelcomeMove::Edge(delta.signum()));
                self.pending_cues.push(WelcomeCue::Bump);
            } else {
                let next = raw as usize;
                self.selected = next;
                self.focus_changed_at = now;
                self.pending_moves.push(WelcomeMove::Moved { delta, next });
                self.pending_cues.push(WelcomeCue::Focus(next));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(action: Action) -> Input {
        let mut i = Input::default();
        i.pressed.push(action);
        i
    }

    #[test]
    fn picker_navigates_bumps_and_confirms_into_localized_welcome() {
        let mut st = WelcomeState::new(0.0);
        assert_eq!(st.stage, WelcomeStage::Picker);
        assert_eq!(st.selected, 0);

        // With 2 concrete languages, going left at index 0 triggers a boundary bump.
        if !WelcomeState::wraps() {
            assert_eq!(st.handle_input(&press(Action::Left), 0.1), None);
            assert_eq!(st.selected, 0);
            assert_eq!(st.take_moves(), vec![WelcomeMove::Edge(-1)]);
            assert_eq!(st.take_cues(), vec![WelcomeCue::Bump]);
        }

        // Moving right selects index 1 with a pitch-mapped focus cue.
        assert_eq!(st.handle_input(&press(Action::Right), 0.2), None);
        assert_eq!(st.selected, 1);
        assert_eq!(st.take_moves(), vec![WelcomeMove::Moved { delta: 1, next: 1 }]);
        assert_eq!(st.take_cues(), vec![WelcomeCue::Focus(1)]);

        // Pressing A confirms English and launches Welcome stage.
        let chosen = st.handle_input(&press(Action::A), 0.5);
        assert_eq!(chosen, Some(Language::En));
        assert!(matches!(st.stage, WelcomeStage::Welcome { chosen: Language::En, .. }));
        assert_eq!(st.take_cues(), vec![WelcomeCue::ConfirmSpark]);
        assert!(st.take_rumble());

        // Chime fires after WELCOME_CHIME_DELAY; animation finishes after WELCOME_ANIM_SECONDS.
        st.tick(0.5 + WELCOME_CHIME_DELAY + 0.01);
        assert_eq!(st.take_cues(), vec![WelcomeCue::WelcomeChime]);
        assert!(!st.finished);

        // Pressing A before WELCOME_SKIP_AFTER does not skip.
        st.handle_input(&press(Action::A), 0.5 + 0.5);
        assert!(!st.finished);

        st.tick(0.5 + WELCOME_ANIM_SECONDS + 0.01);
        assert!(st.finished);
    }

    #[test]
    fn skip_works_after_grace_period() {
        let mut st = WelcomeState::new(0.0);
        let _ = st.handle_input(&press(Action::A), 1.0);
        st.handle_input(&press(Action::A), 1.0 + WELCOME_SKIP_AFTER + 0.05);
        assert!(st.finished);
    }
}
