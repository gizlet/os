//! Buttons and actions.
//!
//! rayui collects the physical state of every button each frame from the
//! keyboard, raylib's gamepads and, on Gizlet OS, the handheld's own evdev
//! devices. The button test draws that state as it is; the pages get
//! [`Action`]s, with auto-repeat for held directions and the A/B swap applied
//! to controller buttons (the keyboard's Enter and Escape keep their meaning).
//! A button pressed and released between two frames still counts as a press.

pub use rayui::platform::input::{Button, RawPad, TextInput};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    Up,
    Down,
    Left,
    Right,
    A,
    B,
    X,
    Y,
    L,
    R,
    Start,
    Select,
    VolumeUp,
    VolumeDown,
    Home,
}

impl Action {
    pub const ALL: [Action; 15] = [
        Action::Up,
        Action::Down,
        Action::Left,
        Action::Right,
        Action::A,
        Action::B,
        Action::X,
        Action::Y,
        Action::L,
        Action::R,
        Action::Start,
        Action::Select,
        Action::VolumeUp,
        Action::VolumeDown,
        Action::Home,
    ];

    pub fn parse(name: &str) -> Option<Action> {
        Action::ALL.into_iter().find(|a| format!("{a:?}").eq_ignore_ascii_case(name))
    }

    fn repeats(self) -> bool {
        matches!(
            self,
            Action::Up | Action::Down | Action::Left | Action::Right | Action::VolumeUp | Action::VolumeDown
        )
    }
}

#[derive(Default)]
pub struct Input {
    pub pressed: Vec<Action>,
    pub held: Vec<Action>,
    pub text: Vec<TextInput>,
}

impl Input {
    pub fn pressed(&self, a: Action) -> bool {
        self.pressed.contains(&a)
    }

    pub fn held(&self, a: Action) -> bool {
        self.held.contains(&a)
    }
}

const REPEAT_DELAY: f32 = 0.38;
const REPEAT_EVERY: f32 = 0.075;
const STICK: f32 = 0.55;

fn actions_of(pad: &RawPad, swap_ab: bool, out: &mut Vec<Action>) {
    let (lx, ly) = (pad.axes[0], pad.axes[1]);
    let (a, b) = if swap_ab { (Button::B, Button::A) } else { (Button::A, Button::B) };
    let pairs = [
        (Action::Up, pad.down(Button::Up) || ly < -STICK),
        (Action::Down, pad.down(Button::Down) || ly > STICK),
        (Action::Left, pad.down(Button::Left) || lx < -STICK),
        (Action::Right, pad.down(Button::Right) || lx > STICK),
        (Action::A, pad.down(a)),
        (Action::B, pad.down(b)),
        (Action::X, pad.down(Button::X)),
        (Action::Y, pad.down(Button::Y)),
        (Action::L, pad.down(Button::L1)),
        (Action::R, pad.down(Button::R1)),
        (Action::Start, pad.down(Button::Start)),
        (Action::Select, pad.down(Button::Select)),
        (Action::VolumeUp, pad.down(Button::VolumeUp)),
        (Action::VolumeDown, pad.down(Button::VolumeDown)),
        (Action::Home, pad.down(Button::Home)),
    ];
    for (action, down) in pairs {
        if down && !out.contains(&action) {
            out.push(action);
        }
    }
}

/// Held actions with how long they have been held and when they next repeat.
#[derive(Default)]
struct Repeater {
    held_for: Vec<(Action, f32, f32)>,
}

impl Repeater {
    /// Adds this frame's actions to `input`: those in `presses` (pressed since
    /// the last frame, held now or not) as pressed; each in `down` as held,
    /// and as pressed when it starts and when a held direction repeats. Actions
    /// come in [`Action::ALL`]'s order whatever reported them, moves first.
    fn step(&mut self, presses: &[Action], down: &[Action], dt: f32, input: &mut Input) {
        let mut held_for = Vec::new();
        for a in Action::ALL {
            let held = down.contains(&a);
            if held {
                input.held.push(a);
            }
            if presses.contains(&a) {
                input.pressed.push(a);
                if held {
                    // A fresh press that is still held: its repeats start over.
                    held_for.push((a, 0.0, REPEAT_DELAY));
                }
                continue;
            }
            if !held {
                continue;
            }
            match self.held_for.iter().find(|(h, _, _)| *h == a) {
                None => {
                    input.pressed.push(a);
                    held_for.push((a, 0.0, REPEAT_DELAY));
                }
                Some(&(_, t, mut next)) => {
                    let t = t + dt;
                    if a.repeats() && t >= next {
                        next += REPEAT_EVERY;
                        input.pressed.push(a);
                    }
                    held_for.push((a, t, next));
                }
            }
        }
        self.held_for = held_for;
    }
}

#[derive(Default)]
pub struct Controls {
    repeater: Repeater,
    raw: rayui::platform::input::Controls,
}

impl Controls {
    /// Names of the connected controllers.
    pub fn gamepads(&self) -> Vec<String> {
        self.raw.gamepads()
    }

    /// Reads this frame's controls. While `text_mode` is on, the keyboard types
    /// instead of pressing buttons, except for the arrow keys.
    pub fn read(&mut self, dt: f32, time: f64, text_mode: bool, swap_ab: bool) -> (Input, RawPad) {
        let raw = self.raw.read_raw(time, text_mode);
        let mut input = Input { text: raw.text.clone(), ..Input::default() };
        let mut presses = Vec::new();
        actions_of(self.raw.presses(), swap_ab, &mut presses);
        let mut down = Vec::new();
        actions_of(&raw.pad, swap_ab, &mut down);
        actions_of(&raw.keys, false, &mut down);
        self.repeater.step(&presses, &down, dt, &mut input);
        (input, raw.merged())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swapping_a_and_b_applies_to_controllers_only() {
        let mut pad = RawPad::default();
        pad.set(Button::A);
        let mut down = Vec::new();
        actions_of(&pad, true, &mut down);
        assert_eq!(down, [Action::B]);
        down.clear();
        actions_of(&pad, false, &mut down);
        assert_eq!(down, [Action::A]);
    }

    #[test]
    fn directions_repeat_and_buttons_do_not() {
        let mut repeater = Repeater::default();
        let mut input = Input::default();
        repeater.step(&[], &[Action::Down, Action::A], 0.016, &mut input);
        assert_eq!(input.pressed, [Action::Down, Action::A]);
        let mut pressed = Vec::new();
        for _ in 0..30 {
            let mut input = Input::default();
            repeater.step(&[], &[Action::Down, Action::A], 0.02, &mut input);
            assert_eq!(input.held, [Action::Down, Action::A]);
            pressed.extend(input.pressed);
        }
        assert!(pressed.len() >= 2 && pressed.iter().all(|a| *a == Action::Down), "{pressed:?}");
    }

    #[test]
    fn quick_pad_taps_type_without_a_held_frame() {
        let mut repeater = Repeater::default();
        let mut keyboard = crate::keyboard::Keyboard::passphrase("Wi-Fi".into(), "test".into());
        for frame in 0..2 {
            let mut taps = RawPad::default();
            taps.set(Button::B);
            let mut presses = Vec::new();
            actions_of(&taps, true, &mut presses);
            let mut input = Input::default();
            repeater.step(&presses, &[], 0.05, &mut input);
            assert_eq!(input.pressed, [Action::A]);
            assert!(input.held.is_empty());
            keyboard.a_input(input.pressed(Action::A), input.held(Action::A), frame as f64 * 0.05);
        }
        assert_eq!(keyboard.text, "qq");
    }

    #[test]
    fn captured_press_and_held_state_start_one_repeat_timer() {
        let mut repeater = Repeater::default();
        let mut input = Input::default();
        repeater.step(&[Action::Right], &[Action::Right], 0.1, &mut input);
        assert_eq!(input.pressed, [Action::Right]);
        let mut held = Input::default();
        repeater.step(&[], &[Action::Right], 0.2, &mut held);
        assert!(held.pressed.is_empty());
        repeater.step(&[], &[], 0.05, &mut Input::default());
        let mut tapped = Input::default();
        repeater.step(&[Action::Right], &[], 0.05, &mut tapped);
        assert_eq!(tapped.pressed, [Action::Right]);
        assert!(tapped.held.is_empty());
    }

    #[test]
    fn moves_come_before_a_tapped_button() {
        let mut repeater = Repeater::default();
        let mut input = Input::default();
        // A tapped on the handheld while the stick is pushed down.
        repeater.step(&[Action::A], &[Action::Down], 0.016, &mut input);
        assert_eq!(input.pressed, [Action::Down, Action::A]);
        assert_eq!(input.held, [Action::Down]);
    }
}
