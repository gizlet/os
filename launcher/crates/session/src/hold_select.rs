//! Holding SELECT keeps the system home. Whenever the profile's launcher is about to take the
//! screen (as the handheld starts, again after it failed, back from an app it opened), a person
//! who holds SELECT for [`HOLD`] gets the built-in Launcher's home instead, as after quitting the
//! launcher from the FN menu, until they go back to it from the dock. It is the way out of a
//! launcher that keeps failing, or takes the handheld down, as it starts: nothing is counted or
//! decided for the person.
//!
//! The built-in Launcher looks as the handheld starts, before it hands the screen over, and
//! `gizlet run --launcher-mode ID` every time the session starts the launcher. SELECT is wherever
//! the device's input mapping puts it, on any gamepad but the virtual ones apps make
//! ([`crate::uinput_broker`]): a button, a D-pad direction reported as a hat axis, or an analog
//! trigger, each read as gizlet-device-input reads it.

use gizlet_device_input::{Button, InputConfig, Pad};
use std::time::Duration;

/// How long SELECT must stay down: longer than a game's SELECT+START quit holds it.
pub const HOLD: Duration = Duration::from_secs(1);

/// Whether a controller in the state `pad` presses SELECT under `config`.
pub fn presses_select(config: &InputConfig, pad: &Pad) -> bool {
    config.resolve_presses(pad)[Button::Select as usize]
}

/// How far an analog trigger at `value` is pulled, 0..1 from the bottom of its range, as
/// gizlet-device-input reads it.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn pulled(value: i32, min: i32, max: i32) -> f32 {
    if max <= min {
        return 0.0;
    }
    ((value - min) as f32 / (max - min) as f32).clamp(0.0, 1.0)
}

/// Whether a gamepad holds SELECT now and still holds it [`HOLD`] later, looked at every 50 ms.
/// False at once while it is up, so nothing waits unless someone holds it.
#[cfg(target_os = "linux")]
pub fn held() -> bool {
    let config = InputConfig::load_mapping();
    let pads = evdev::Gamepads::open();
    let started = std::time::Instant::now();
    loop {
        if !pads.states().iter().any(|pad| presses_select(&config, pad)) {
            return false;
        }
        if started.elapsed() >= HOLD {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// No gamepads are read off Linux.
#[cfg(not(target_os = "linux"))]
pub fn held() -> bool {
    false
}

#[cfg(target_os = "linux")]
mod evdev {
    //! The gamepads as they are now, read without grabbing them: their keys (`EVIOCGKEY`) and axes
    //! (`EVIOCGABS`).
    use super::pulled;
    use crate::confirm::{hat_keys, pad_of, stick_keys, ABS_HAT0X, ABS_HAT0Y, ABS_X, ABS_Y, KEYS};
    use gizlet_device_input::Pad;
    use std::fs::{File, OpenOptions};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;

    const KEY_BYTES: usize = 0x300 / 8;
    /// `EVIOCGKEY(len)`: `_IOC(_IOC_READ, 'E', 0x18, len)`.
    const EVIOCGKEY: libc::c_ulong = (2 << 30) | ((KEY_BYTES as libc::c_ulong) << 16) | (0x45 << 8) | 0x18;
    /// `EVIOCGBIT(EV_KEY, len)`: `_IOC(_IOC_READ, 'E', 0x20 + EV_KEY, len)`.
    const EVIOCGBIT_KEY: libc::c_ulong = (2 << 30) | ((KEY_BYTES as libc::c_ulong) << 16) | (0x45 << 8) | 0x21;
    /// `EVIOCGBIT(EV_ABS, 8)`: the axes a device has.
    const EVIOCGBIT_ABS: libc::c_ulong = (2 << 30) | (8 << 16) | (0x45 << 8) | 0x23;
    /// `EVIOCGABS(abs)`: `_IOR('E', 0x40 + abs, struct input_absinfo)`, 24 bytes.
    const fn eviocgabs(abs: u16) -> libc::c_ulong {
        (2 << 30) | (24 << 16) | (0x45 << 8) | (0x40 + abs as libc::c_ulong)
    }
    const ABS_Z: u16 = 0x02;
    const ABS_RX: u16 = 0x03;
    const ABS_RY: u16 = 0x04;
    const ABS_RZ: u16 = 0x05;
    const ABS_GAS: u16 = 0x09;
    const ABS_BRAKE: u16 = 0x0a;
    /// The face buttons: a device with one is a gamepad.
    const FACE: [u16; 4] = [0x130, 0x131, 0x133, 0x134];

    fn bits(file: &File, request: libc::c_ulong) -> Option<[u8; KEY_BYTES]> {
        let mut bits = [0u8; KEY_BYTES];
        (unsafe { libc::ioctl(file.as_raw_fd(), request as _, bits.as_mut_ptr()) } >= 0).then_some(bits)
    }

    fn bit(bits: &[u8], code: u16) -> bool {
        bits.get(code as usize / 8).is_some_and(|b| b & (1 << (code % 8)) != 0)
    }

    /// An axis's value, minimum and maximum.
    fn abs(file: &File, code: u16) -> Option<(i32, i32, i32)> {
        let mut info = [0i32; 6];
        (unsafe { libc::ioctl(file.as_raw_fd(), eviocgabs(code) as _, info.as_mut_ptr()) } >= 0).then_some((info[0], info[1], info[2]))
    }

    struct Gamepad {
        file: File,
        /// The axes it has (`EVIOCGBIT(EV_ABS)`).
        axes: [u8; 8],
    }

    /// Every gamepad in `/dev/input` but the virtual ones apps make.
    pub struct Gamepads(Vec<Gamepad>);

    impl Gamepads {
        pub fn open() -> Gamepads {
            let Ok(dir) = std::fs::read_dir("/dev/input") else { return Gamepads(Vec::new()) };
            // Sample live EVIOCGKEY bitmaps on both physical gamepads and gizlet-vpad/*
            // without skipping physical pads: hold_select does not consume events, and
            // reading physical EVIOCGKEY guarantees holding SELECT escapes a crashing
            // custom launcher even while gizlet-inputd defers SELECT for virtual FN.
            let pads = dir
                .flatten()
                .filter(|entry| entry.file_name().to_string_lossy().starts_with("event"))
                .filter_map(|entry| OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC).open(entry.path()).ok())
                .filter(|file| !gizlet_device::virtual_input::is_broker_device_fd(file.as_raw_fd()))
                .filter(|file| bits(file, EVIOCGBIT_KEY).is_some_and(|caps| FACE.iter().any(|&code| bit(&caps, code))))
                .map(|file| {
                    let mut axes = [0u8; 8];
                    if unsafe { libc::ioctl(file.as_raw_fd(), EVIOCGBIT_ABS as _, axes.as_mut_ptr()) } < 0 {
                        axes = [0; 8];
                    }
                    Gamepad { file, axes }
                })
                .collect();
            Gamepads(pads)
        }

        /// Each one's state now, as gizlet-device-input reads a gamepad: its keys, a D-pad reported
        /// as a hat axis, and analog triggers, on Brake and Gas where Z and RZ are a right stick.
        pub fn states(&self) -> Vec<Pad> {
            self.0
                .iter()
                .filter_map(|pad| {
                    let has = |code: u16| bit(&pad.axes, code);
                    let keys = bits(&pad.file, EVIOCGKEY)?;
                    let mut down = KEYS.map(|(code, _)| bit(&keys, code));
                    for axis in [ABS_HAT0X, ABS_HAT0Y].into_iter().filter(|&axis| has(axis)) {
                        if let Some((value, _, _)) = abs(&pad.file, axis) {
                            for (i, held) in hat_keys(axis, value).into_iter().flatten() {
                                down[i] |= held;
                            }
                        }
                    }
                    for axis in [ABS_X, ABS_Y].into_iter().filter(|&axis| has(axis)) {
                        if let Some((value, min, max)) = abs(&pad.file, axis) {
                            for (i, held) in stick_keys(axis, value, min, max).into_iter().flatten() {
                                down[i] |= held;
                            }
                        }
                    }
                    let mut state = pad_of(&down);
                    let brake_gas = has(ABS_BRAKE) && has(ABS_GAS) && !has(ABS_RX) && !has(ABS_RY);
                    let triggers = if brake_gas { [ABS_BRAKE, ABS_GAS] } else { [ABS_Z, ABS_RZ] };
                    for (slot, axis) in [4, 5].into_iter().zip(triggers) {
                        if let Some((value, min, max)) = has(axis).then(|| abs(&pad.file, axis)).flatten() {
                            state.axes[slot] = state.axes[slot].max(pulled(value, min, max));
                        }
                    }
                    Some(state)
                })
                .collect()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::confirm::{hat_keys, pad_of, stick_keys, ABS_HAT0Y, ABS_Y, KEYS};

    fn pad(names: &[&str]) -> Pad {
        pad_of(&KEYS.map(|(_, name)| names.contains(&name)))
    }

    fn mapping(select: &str) -> InputConfig {
        InputConfig::parse(&format!(r#"{{"version":1,"gamepad":{{"select":["{select}"]}}}}"#)).unwrap()
    }

    #[test]
    fn select_is_where_the_mapping_puts_it() {
        let default = InputConfig::default();
        assert!(presses_select(&default, &pad(&["back"])), "BTN_SELECT, by default");
        assert!(presses_select(&default, &pad(&["back", "start"])), "with START held too");
        assert!(!presses_select(&default, &pad(&["start"])));
        assert!(!presses_select(&default, &pad(&[])));
        let moved = mapping("right_shoulder");
        assert!(presses_select(&moved, &pad(&["right_shoulder"])));
        assert!(!presses_select(&moved, &pad(&["back"])), "a mapping that moves SELECT moves it");
    }

    #[test]
    fn select_on_a_hat_or_an_analog_trigger_counts_too() {
        // A D-pad reported as a hat axis, held down.
        let mut down = [false; KEYS.len()];
        for (i, held) in hat_keys(ABS_HAT0Y, 1).into_iter().flatten() {
            down[i] |= held;
        }
        assert!(presses_select(&mapping("dpad_down"), &pad_of(&down)));
        assert!(!presses_select(&mapping("dpad_up"), &pad_of(&down)));
        // A D-pad direction emulated on the left stick (stickless D-Pad-as-Left-Stick mode).
        let mut stick_down = [false; KEYS.len()];
        for (i, held) in stick_keys(ABS_Y, 32767, -32768, 32767).into_iter().flatten() {
            stick_down[i] |= held;
        }
        assert!(presses_select(&mapping("dpad_down"), &pad_of(&stick_down)));
        assert!(!presses_select(&mapping("dpad_up"), &pad_of(&stick_down)));
        // An analog trigger, 0..255 or -32768..32767, counts once pulled past half.
        let trigger = |value, min, max| {
            let mut pad = Pad::default();
            pad.axes[4] = pulled(value, min, max);
            presses_select(&mapping("left_trigger"), &pad)
        };
        assert!(trigger(200, 0, 255));
        assert!(!trigger(60, 0, 255));
        assert!(trigger(20000, -32768, 32767));
        assert!(!trigger(-30000, -32768, 32767));
        assert_eq!(pulled(5, 0, 0), 0.0, "an axis without a range is at rest");
    }
}
