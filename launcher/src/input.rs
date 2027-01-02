//! Buttons and actions.
//!
//! `gizlet-device-input` (through `rayui::platform::input::Controls`) reads the
//! keyboard, raylib's gamepads and, on Gizlet OS, the handheld's own evdev
//! devices, applying `GIZLET_INPUT_CONFIG` and the A/B swap setting on
//! controllers (the keyboard keeps its own mapping). The button test displays
//! the resulting Gizlet buttons directly; the pages get [`Action`]s with
//! auto-repeat for held directions. A button pressed and released between two
//! frames still counts as a press.

pub use rayui::platform::input::{Button, Capabilities, LedPosition, LedZone, RawPad, TextInput};
use gizlet_device::fn_debounce::FnDebounce;
use std::time::Instant;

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
    L2,
    R2,
    Start,
    Select,
    VolumeUp,
    VolumeDown,
    Home,
}

impl Action {
    pub const ALL: [Action; 17] = [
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
        Action::L2,
        Action::R2,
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
            Action::Up
                | Action::Down
                | Action::Left
                | Action::Right
                | Action::L2
                | Action::R2
                | Action::VolumeUp
                | Action::VolumeDown
        )
    }

    fn repeat_interval(self) -> f32 {
        match self {
            Action::L2 | Action::R2 => TRIGGER_REPEAT_EVERY,
            _ => REPEAT_EVERY,
        }
    }
}

#[derive(Default)]
pub struct Input {
    pub pressed: Vec<Action>,
    pub repeated: Vec<Action>,
    pub held: Vec<Action>,
    pub text: Vec<TextInput>,
}

impl Input {
    pub fn pressed(&self, a: Action) -> bool {
        self.pressed.contains(&a)
    }

    pub fn just_pressed(&self, a: Action) -> bool {
        self.pressed.contains(&a) && !self.repeated.contains(&a)
    }

    pub fn held(&self, a: Action) -> bool {
        self.held.contains(&a)
    }
}

const REPEAT_DELAY: f32 = 0.38;
const REPEAT_EVERY: f32 = 0.075;
const TRIGGER_REPEAT_EVERY: f32 = 0.12;
const STICK: f32 = 0.55;

fn actions_of(pad: &RawPad, stick: f32, out: &mut Vec<Action>) {
    let (lx, ly) = (pad.axes[0], pad.axes[1]);
    let pairs = [
        (Action::Up, pad.down(Button::Up) || ly < -stick),
        (Action::Down, pad.down(Button::Down) || ly > stick),
        (Action::Left, pad.down(Button::Left) || lx < -stick),
        (Action::Right, pad.down(Button::Right) || lx > stick),
        (Action::A, pad.down(Button::A)),
        (Action::B, pad.down(Button::B)),
        (Action::X, pad.down(Button::X)),
        (Action::Y, pad.down(Button::Y)),
        (Action::L, pad.down(Button::L1)),
        (Action::R, pad.down(Button::R1)),
        (Action::L2, pad.down(Button::L2)),
        (Action::R2, pad.down(Button::R2)),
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
    fn_debounce: FnDebounce,
}

impl Repeater {
    /// Adds this frame's actions to `input`: those in `presses` (pressed since
    /// the last frame, held now or not) as pressed; each in `down` as held,
    /// and as pressed when it starts and when a held direction repeats. Actions
    /// come in [`Action::ALL`]'s order whatever reported them, moves first.
    fn step(&mut self, presses: &[Action], down: &[Action], dt: f32, input: &mut Input) {
        self.step_at(presses, down, dt, Instant::now(), input);
    }

    fn step_at(&mut self, presses: &[Action], down: &[Action], dt: f32, now: Instant, input: &mut Input) {
        let mut held_for = Vec::new();
        for a in Action::ALL {
            let held = down.contains(&a);
            if held {
                input.held.push(a);
            }
            if a == Action::Home {
                let was_held = self.held_for.iter().any(|(h, _, _)| *h == Action::Home);
                let tapped = presses.contains(&Action::Home);
                let triggered = if tapped {
                    // A fresh press while already held last frame implies a
                    // release-and-remake bounce occurred between frames.
                    if was_held {
                        self.fn_debounce.on_release(now);
                    }
                    let ok = self.fn_debounce.on_press(now);
                    if !held {
                        self.fn_debounce.on_release(now);
                    }
                    ok
                } else if held {
                    !was_held && self.fn_debounce.on_press(now)
                } else {
                    if was_held {
                        self.fn_debounce.on_release(now);
                    }
                    false
                };
                if triggered {
                    input.pressed.push(Action::Home);
                }
                if held {
                    held_for.push((Action::Home, 0.0, REPEAT_DELAY));
                }
                continue;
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
                        // Schedule the next repeat a full interval after `t` so
                        // frame hitches (`dt > repeat_interval`) never build up
                        // catch-up debt that fires back-to-back steps on recovery.
                        next = t + a.repeat_interval();
                        input.pressed.push(a);
                        input.repeated.push(a);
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

    /// Whether the effective gamepad mapping swaps A and B, for button hints.
    ///
    /// A mapping loaded from `GIZLET_INPUT_CONFIG` decides A and B itself
    /// (`device-input` ignores `swap_ab`), so hints follow the resolved file
    /// mapping rather than `swap_ab`.
    pub fn swap_ab_hints(&self, swap_ab: bool) -> bool {
        gizlet_device::input_resolve::effective_swap_ab(self.raw.config(), swap_ab)
    }

    /// Reads this frame's controls.
    pub fn read(&mut self, dt: f32, time: f64, swap_ab: bool) -> (Input, RawPad) {
        self.raw.swap_ab = swap_ab;
        let raw = self.raw.read_raw(time);
        let stick = STICK.max(self.raw.config().deadzone[0]);
        let mut input = Input { text: raw.text.clone(), ..Input::default() };
        let mut presses = Vec::new();
        actions_of(self.raw.presses(), stick, &mut presses);
        let mut down = Vec::new();
        actions_of(&raw.pad, stick, &mut down);
        actions_of(&raw.keys, stick, &mut down);
        self.repeater.step(&presses, &down, dt, &mut input);
        (input, raw.merged())
    }

    /// Returns the rumble and gamepad RGB LED capabilities currently available.
    pub fn capabilities(&self) -> Capabilities {
        self.raw.capabilities()
    }

    /// Drives dual-motor controller rumble (`strong`, `weak` in `0..=1`) for `duration_ms`.
    pub fn rumble(&mut self, strong: f32, weak: f32, duration_ms: u32) {
        self.raw.rumble(strong, weak, duration_ms);
    }

    /// Stops any active controller rumble effect immediately.
    pub fn stop_rumble(&mut self) {
        self.raw.stop_rumble();
    }

    /// Sets every writable gamepad LED zone to `(r, g, b)`.
    pub fn set_led(&mut self, r: u8, g: u8, b: u8) {
        self.raw.set_led(r, g, b);
    }

    /// Sets a single gamepad LED `zone` (index into `capabilities().leds`) to `(r, g, b)`.
    pub fn set_led_zone(&mut self, zone: usize, r: u8, g: u8, b: u8) {
        self.raw.set_led_zone(zone, r, g, b);
    }

    /// Turns off all writable gamepad LED zones.
    pub fn clear_leds(&mut self) {
        self.raw.clear_leds();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gizlet_device_input::{InputConfig, Pad, Raw};

    #[test]
    fn swapping_a_and_b_is_resolved_by_device_input_for_controllers_only() {
        let mut east = Pad::default();
        east.buttons[gizlet_device_input::position_index("east").unwrap()] = true;
        let mut raw_pad_input = Raw { keys: 0, pads: vec![east] };

        let mut swapped = InputConfig::default();
        swapped.swap_ab(true);
        let mapped = swapped.resolve(&raw_pad_input);
        assert!(mapped.down(gizlet_device_input::Button::B));
        assert!(!mapped.down(gizlet_device_input::Button::A));

        let mut pad = RawPad::default();
        pad.set(Button::B);
        let mut down = Vec::new();
        actions_of(&pad, STICK, &mut down);
        assert_eq!(down, [Action::B]);

        // Keyboard A keeps its meaning when swap_ab is enabled.
        raw_pad_input.pads.clear();
        raw_pad_input.set_key("Enter");
        let mapped_keys = swapped.resolve(&raw_pad_input);
        assert!(mapped_keys.down(gizlet_device_input::Button::A));
        assert!(!mapped_keys.down(gizlet_device_input::Button::B));
    }

    #[test]
    fn swap_ab_hints_follow_resolved_mapping_when_loaded_from_file() {
        let default_controls = Controls {
            repeater: Repeater::default(),
            raw: rayui::platform::input::Controls::with_config(InputConfig::default()),
        };
        assert!(!default_controls.swap_ab_hints(false));
        assert!(default_controls.swap_ab_hints(true));

        let file_default = InputConfig::parse(r#"{"version":1,"gamepad":{"a":["east"],"b":["south"]}}"#).unwrap();
        let file_default_controls = Controls {
            repeater: Repeater::default(),
            raw: rayui::platform::input::Controls::with_config(file_default),
        };
        assert!(!file_default_controls.swap_ab_hints(false));
        assert!(!file_default_controls.swap_ab_hints(true));

        let file_swapped = InputConfig::parse(r#"{"version":1,"gamepad":{"a":["south"],"b":["east"]}}"#).unwrap();
        let file_swapped_controls = Controls {
            repeater: Repeater::default(),
            raw: rayui::platform::input::Controls::with_config(file_swapped),
        };
        assert!(file_swapped_controls.swap_ab_hints(false));
        assert!(file_swapped_controls.swap_ab_hints(true));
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
            // device-input already resolved the physical tap into Gizlet Button::A.
            let mut taps = RawPad::default();
            taps.set(Button::A);
            let mut presses = Vec::new();
            actions_of(&taps, STICK, &mut presses);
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

    #[test]
    fn controls_expose_feedback_capabilities_and_commands() {
        let mut controls = Controls {
            repeater: Repeater::default(),
            raw: rayui::platform::input::Controls::with_config(InputConfig::default()),
        };
        let caps: Capabilities = controls.capabilities();
        assert_eq!(caps.rumble, caps.rumble_devices > 0);
        for zone in &caps.leds {
            let _: LedPosition = zone.position;
            let _: &LedZone = zone;
        }
        controls.rumble(0.7, 0.3, 120);
        controls.stop_rumble();
        controls.set_led(255, 64, 0);
        controls.set_led_zone(0, 0, 255, 128);
        controls.clear_leds();
    }

    #[test]
    fn l2_and_r2_decode_parse_and_auto_repeat_with_just_pressed_distinction() {
        assert_eq!(Action::parse("l2"), Some(Action::L2));
        assert_eq!(Action::parse("R2"), Some(Action::R2));
        let mut pad = RawPad::default();
        pad.set(Button::L2);
        pad.set(Button::R2);
        let mut down = Vec::new();
        actions_of(&pad, STICK, &mut down);
        assert_eq!(down, [Action::L2, Action::R2]);

        let mut repeater = Repeater::default();
        let mut first = Input::default();
        repeater.step(&[], &[Action::L2, Action::R2], 0.016, &mut first);
        assert_eq!(first.pressed, [Action::L2, Action::R2]);
        assert!(first.repeated.is_empty());
        assert!(first.just_pressed(Action::L2));
        assert!(first.just_pressed(Action::R2));

        // Before REPEAT_DELAY (0.38s): no repeat ticks yet.
        for _ in 0..18 {
            let mut next = Input::default();
            repeater.step(&[], &[Action::L2, Action::R2], 0.02, &mut next);
            assert!(next.pressed.is_empty());
            assert!(next.repeated.is_empty());
            assert_eq!(next.held, [Action::L2, Action::R2]);
        }

        // Continue holding past 0.38s + multiple 0.12s trigger intervals.
        let mut repeat_ticks = 0usize;
        for _ in 0..25 {
            let mut next = Input::default();
            repeater.step(&[], &[Action::L2, Action::R2], 0.02, &mut next);
            if !next.pressed.is_empty() {
                assert_eq!(next.pressed, [Action::L2, Action::R2]);
                assert_eq!(next.repeated, [Action::L2, Action::R2]);
                assert!(!next.just_pressed(Action::L2));
                assert!(!next.just_pressed(Action::R2));
                repeat_ticks += 1;
            }
        }
        assert!(repeat_ticks >= 3, "L2/R2 should auto-repeat at 0.12s after 0.38s delay, got {repeat_ticks}");
    }

    #[test]
    fn frame_stutter_does_not_burst_back_to_back_repeats_on_recovery() {
        let mut repeater = Repeater::default();
        let mut first = Input::default();
        repeater.step(&[], &[Action::Right], 0.016, &mut first);
        assert_eq!(first.pressed, [Action::Right]);

        // Several 100 ms stalled frames cross REPEAT_DELAY (0.38s) with dt > REPEAT_EVERY (0.075s).
        for _ in 0..6 {
            repeater.step(&[], &[Action::Right], 0.1, &mut Input::default());
        }

        // Once 60 FPS resumes, the next few 16 ms frames must not fire immediate catch-up bursts.
        let mut immediate_repeats = 0usize;
        for _ in 0..4 {
            let mut input = Input::default();
            repeater.step(&[], &[Action::Right], 0.016, &mut input);
            if input.pressed(Action::Right) {
                immediate_repeats += 1;
            }
        }
        assert_eq!(immediate_repeats, 0, "expected full REPEAT_EVERY cooldown after stutter");

        // After a full REPEAT_EVERY (0.075s = 5 × 16 ms), normal repeating resumes.
        let mut resumed = Input::default();
        repeater.step(&[], &[Action::Right], 0.016, &mut resumed);
        assert_eq!(resumed.pressed, [Action::Right]);
        assert_eq!(resumed.repeated, [Action::Right]);
    }

    #[test]
    fn home_action_debounces_release_and_interframe_bounce_without_affecting_other_buttons() {
        use std::time::Duration;
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        let mut repeater = Repeater::default();

        // 1. First Home press fires immediately; A on the same frame also fires.
        let mut f1 = Input::default();
        repeater.step_at(&[Action::Home, Action::A], &[Action::Home], 0.016, t0, &mut f1);
        assert_eq!(f1.pressed, [Action::A, Action::Home]);
        assert_eq!(f1.held, [Action::Home]);

        // 2. Inter-frame bounce (was_held=true and tapped=true) is suppressed while A still passes.
        let mut f2 = Input::default();
        repeater.step_at(&[Action::Home, Action::A], &[Action::Home], 0.016, t0 + ms(16), &mut f2);
        assert_eq!(f2.pressed, [Action::A]);

        // 3. Release arms the 60 ms cooldown; bounce 20 ms later is suppressed.
        let mut f3 = Input::default();
        repeater.step_at(&[], &[], 0.016, t0 + ms(80), &mut f3);
        assert!(f3.pressed.is_empty());

        let mut f4 = Input::default();
        repeater.step_at(&[Action::Home], &[], 0.016, t0 + ms(100), &mut f4);
        assert!(f4.pressed.is_empty(), "single-frame release bounce must be suppressed");

        // 4. Cooldown extended to t0 + 160 ms; still blocked at 159 ms, allowed after release + 60 ms.
        let mut f5 = Input::default();
        repeater.step_at(&[Action::Home], &[Action::Home], 0.016, t0 + ms(159), &mut f5);
        assert!(f5.pressed.is_empty());

        // Release the suppressed hold at 170 ms -> cooldown until 230 ms.
        repeater.step_at(&[], &[], 0.016, t0 + ms(170), &mut Input::default());
        let mut f6 = Input::default();
        repeater.step_at(&[Action::Home], &[], 0.016, t0 + ms(230), &mut f6);
        assert_eq!(f6.pressed, [Action::Home], "single-frame clean tap (e.g. pulse_mode) fires at 60 ms boundary");

        // 5. Immediate follow-up bounce after single-frame tap is suppressed.
        let mut f7 = Input::default();
        repeater.step_at(&[Action::Home], &[], 0.016, t0 + ms(250), &mut f7);
        assert!(f7.pressed.is_empty());
    }
}
