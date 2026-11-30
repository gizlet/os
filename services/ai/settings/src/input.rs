//! Buttons from the keyboard, raylib's gamepads and, on Linux, the
//! handheld's own evdev devices, merged into one pad each frame.
//!
//! Keyboard: arrows move, Enter is A, Escape or Backspace is B, Tab is X and
//! Space is Y. While the on-screen keyboard is open, typed characters, Enter,
//! Backspace and Escape go to it instead.

use crate::rl::{self, Raylib};

/// A physical button. Face buttons are named by position, Nintendo style:
/// A right, B bottom, X top, Y left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub enum Button {
    Up,
    Down,
    Left,
    Right,
    A,
    B,
    X,
    Y,
    L1,
    R1,
    L2,
    R2,
    Select,
    Start,
    Home,
    L3,
    R3,
    VolumeUp,
    VolumeDown,
    Power,
}

pub const BUTTONS: usize = 20;

/// The physical state of the controls this frame.
#[derive(Clone, Default)]
pub struct RawPad {
    #[allow(dead_code)]
    pub name: Option<String>,
    pub buttons: [bool; BUTTONS],
    /// Left X/Y and right X/Y in -1..1, then the left and right triggers in 0..1.
    pub axes: [f32; 6],
}

impl RawPad {
    pub fn set(&mut self, b: Button) {
        self.buttons[b as usize] = true;
    }
}

/// What the physical keyboard typed this frame.
#[derive(Default)]
pub struct Typed {
    pub chars: Vec<char>,
    pub enter: bool,
    pub backspace: bool,
    pub escape: bool,
}

const PAD: [(i32, Button); 10] = [
    (rl::GAMEPAD_UP, Button::Up),
    (rl::GAMEPAD_DOWN, Button::Down),
    (rl::GAMEPAD_LEFT, Button::Left),
    (rl::GAMEPAD_RIGHT, Button::Right),
    (rl::GAMEPAD_FACE_RIGHT, Button::A),
    (rl::GAMEPAD_FACE_DOWN, Button::B),
    (rl::GAMEPAD_FACE_UP, Button::X),
    (rl::GAMEPAD_FACE_LEFT, Button::Y),
    (rl::GAMEPAD_SELECT, Button::Select),
    (rl::GAMEPAD_START, Button::Start),
];

const DIRS: [Button; 4] = [Button::Up, Button::Down, Button::Left, Button::Right];

/// Menu auto-repeat for a held direction: first after 0.38 s, then every 0.11 s.
fn repeat(held: f32, down: bool, dt: f32) -> (f32, bool) {
    const FIRST: f32 = 0.38;
    const EVERY: f32 = 0.11;
    if !down {
        return (0.0, false);
    }
    let now = held + dt;
    let fires = held >= FIRST && ((held - FIRST) / EVERY).floor() != ((now - FIRST) / EVERY).floor();
    (now, fires)
}

pub struct Controls {
    cur: [bool; BUTTONS],
    prev: [bool; BUTTONS],
    held: [f32; 4],
    repeat: [bool; 4],
    /// Buttons pressed by a script this frame.
    scripted: Vec<Button>,
    swap_ab: bool,
    /// Set while the on-screen keyboard has the editing keys, until they are all released.
    keys_held: bool,
    pub typed: Typed,
    #[cfg(target_os = "linux")]
    evdev: crate::evdev::Evdev,
}

impl Controls {
    pub fn new() -> Controls {
        Controls {
            cur: [false; BUTTONS],
            prev: [false; BUTTONS],
            held: [0.0; 4],
            repeat: [false; 4],
            scripted: Vec::new(),
            swap_ab: swap_ab(),
            keys_held: false,
            typed: Typed::default(),
            #[cfg(target_os = "linux")]
            evdev: crate::evdev::Evdev::default(),
        }
    }

    /// Whether A and B are swapped, as the launcher's A/B setting says.
    pub fn swapped(&self) -> bool {
        self.swap_ab
    }

    pub fn script(&mut self, b: Button) {
        self.scripted.push(b);
    }

    /// Reads the controls for this frame. While `typing`, the keyboard's
    /// characters and editing keys go to [`Controls::typed`] instead.
    pub fn update(&mut self, rl: &Raylib, time: f64, dt: f32, typing: bool) {
        let mut pad = RawPad::default();
        let mut keys = [false; BUTTONS];
        let key = |k: i32| unsafe { (rl.IsKeyDown)(k) };
        for (k, b) in [(rl::KEY_UP, Button::Up), (rl::KEY_DOWN, Button::Down), (rl::KEY_LEFT, Button::Left), (rl::KEY_RIGHT, Button::Right)] {
            if key(k) {
                keys[b as usize] = true;
            }
        }
        self.typed = Typed::default();
        if typing {
            loop {
                let c = unsafe { (rl.GetCharPressed)() };
                if c <= 0 {
                    break;
                }
                if let Some(c) = char::from_u32(c as u32) {
                    self.typed.chars.push(c);
                }
            }
            let pressed = |k: i32| unsafe { (rl.IsKeyPressed)(k) };
            self.typed.enter = pressed(rl::KEY_ENTER);
            self.typed.backspace = pressed(rl::KEY_BACKSPACE);
            self.typed.escape = pressed(rl::KEY_ESCAPE);
        }
        let editing_down = [rl::KEY_ENTER, rl::KEY_ESCAPE, rl::KEY_BACKSPACE].iter().any(|&k| key(k));
        if !typing {
            while unsafe { (rl.GetCharPressed)() } > 0 {}
        }
        if self.page_keys(typing, editing_down) {
            for (k, b) in [(rl::KEY_ENTER, Button::A), (rl::KEY_ESCAPE, Button::B), (rl::KEY_BACKSPACE, Button::B), (rl::KEY_TAB, Button::X), (rl::KEY_SPACE, Button::Y)] {
                if key(k) {
                    keys[b as usize] = true;
                }
            }
        }
        #[cfg(target_os = "linux")]
        let handheld = {
            self.evdev.poll(time);
            self.evdev.state(&mut pad)
        };
        #[cfg(not(target_os = "linux"))]
        let handheld = {
            let _ = time;
            false
        };
        // raylib's DRM platform maps a handheld's buttons its own way; evdev's reading wins.
        if !handheld {
            for g in 0..4 {
                if !unsafe { (rl.IsGamepadAvailable)(g) } {
                    continue;
                }
                for (gb, b) in PAD {
                    if unsafe { (rl.IsGamepadButtonDown)(g, gb) } {
                        pad.set(b);
                    }
                }
            }
        }
        let (x, y) = (pad.axes[0], pad.axes[1]);
        if y < -0.5 {
            pad.set(Button::Up);
        }
        if y > 0.5 {
            pad.set(Button::Down);
        }
        if x < -0.5 {
            pad.set(Button::Left);
        }
        if x > 0.5 {
            pad.set(Button::Right);
        }
        self.prev = self.cur;
        self.cur = merge(pad.buttons, keys, self.swap_ab);
        for (i, d) in DIRS.iter().enumerate() {
            let (held, fires) = repeat(self.held[i], self.cur[*d as usize], dt);
            self.held[i] = held;
            self.repeat[i] = fires;
        }
    }

    /// Whether the page reads the keyboard's keys this frame: not while the
    /// on-screen keyboard has them, nor after it closes until Enter, Escape
    /// and Backspace are all released, so a key that closed it does nothing more.
    fn page_keys(&mut self, typing: bool, editing_down: bool) -> bool {
        if typing {
            self.keys_held = true;
        } else if self.keys_held && !editing_down {
            self.keys_held = false;
        }
        !typing && !self.keys_held
    }

    /// Pressed this frame, or repeating while a direction is held.
    pub fn pressed(&self, b: Button) -> bool {
        if self.scripted.contains(&b) {
            return true;
        }
        let i = b as usize;
        (self.cur[i] && !self.prev[i]) || DIRS.iter().position(|d| *d == b).is_some_and(|d| self.repeat[d])
    }

    /// Ends the frame's scripted presses.
    pub fn end_frame(&mut self) {
        self.scripted.clear();
    }
}

fn swap_ab() -> bool {
    std::env::var("GIZLET_SWAP_AB").is_ok_and(|v| v == "1")
}

/// The buttons down this frame: the gamepad's, with A and B swapped if the
/// setting says so, and the keyboard's, whose Enter confirms and Escape
/// cancels either way.
fn merge(mut pad: [bool; BUTTONS], keys: [bool; BUTTONS], swap: bool) -> [bool; BUTTONS] {
    if swap {
        pad.swap(Button::A as usize, Button::B as usize);
    }
    for (down, key) in pad.iter_mut().zip(keys) {
        *down |= key;
    }
    pad
}

#[cfg(test)]
mod tests {
    use super::{merge, repeat, Button, Controls, BUTTONS};

    #[test]
    fn swapping_a_and_b_leaves_the_keyboard_alone() {
        let only = |b: Button| {
            let mut buttons = [false; BUTTONS];
            buttons[b as usize] = true;
            buttons
        };
        let none = [false; BUTTONS];
        assert_eq!(merge(only(Button::A), none, true), only(Button::B), "the gamepad's A swapped");
        assert_eq!(merge(none, only(Button::A), true), only(Button::A), "Enter still confirms");
        assert_eq!(merge(none, only(Button::B), true), only(Button::B), "Escape still cancels");
        assert_eq!(merge(only(Button::A), none, false), only(Button::A));
    }

    #[test]
    fn a_key_that_closes_the_keyboard_does_nothing_more() {
        let mut c = Controls::new();
        assert!(c.page_keys(false, false));
        assert!(!c.page_keys(true, true), "the keyboard has the keys");
        assert!(!c.page_keys(false, true), "Escape still held after it closed the keyboard");
        assert!(!c.page_keys(false, true));
        assert!(c.page_keys(false, false), "released");
        assert!(c.page_keys(false, true), "a new press counts");
    }

    #[test]
    fn a_held_direction_repeats_after_a_pause() {
        let (mut held, mut fired) = (0.0, 0);
        for _ in 0..60 {
            let (h, f) = repeat(held, true, 1.0 / 60.0);
            held = h;
            fired += f as u32;
        }
        assert!((4..=7).contains(&fired), "{fired}");
        assert_eq!(repeat(0.5, false, 0.1), (0.0, false));
    }
}
