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
//! ([`crate::uinput_broker`]).

use crate::confirm::{pad_of, KEYS};
use gizlet_device_input::{Button, InputConfig};
use std::time::Duration;

/// How long SELECT must stay down: longer than a game's SELECT+START quit holds it.
pub const HOLD: Duration = Duration::from_secs(1);

/// Whether the gamepad positions in `down` (by [`KEYS`]) press SELECT under `config`.
pub fn presses_select(config: &InputConfig, down: &[bool; KEYS.len()]) -> bool {
    config.resolve_presses(&pad_of(down))[Button::Select as usize]
}

/// Whether a gamepad holds SELECT now and still holds it [`HOLD`] later, looked at every 50 ms.
/// False at once while it is up, so nothing waits unless someone holds it.
#[cfg(target_os = "linux")]
pub fn held() -> bool {
    let config = InputConfig::load_mapping();
    let pads = evdev::Gamepads::open();
    let started = std::time::Instant::now();
    loop {
        if !pads.down().iter().any(|down| presses_select(&config, down)) {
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
    //! The gamepads' buttons as they are now (`EVIOCGKEY`), read without grabbing them.
    use super::KEYS;
    use std::fs::{File, OpenOptions};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;

    const KEY_BYTES: usize = 0x300 / 8;
    /// `EVIOCGKEY(len)`: `_IOC(_IOC_READ, 'E', 0x18, len)`.
    const EVIOCGKEY: libc::c_ulong = (2 << 30) | ((KEY_BYTES as libc::c_ulong) << 16) | (0x45 << 8) | 0x18;
    /// `EVIOCGBIT(EV_KEY, len)`: `_IOC(_IOC_READ, 'E', 0x20 + EV_KEY, len)`.
    const EVIOCGBIT_KEY: libc::c_ulong = (2 << 30) | ((KEY_BYTES as libc::c_ulong) << 16) | (0x45 << 8) | 0x21;
    /// The face buttons: a device with one is a gamepad.
    const FACE: [u16; 4] = [0x130, 0x131, 0x133, 0x134];

    fn bits(file: &File, request: libc::c_ulong) -> Option<[u8; KEY_BYTES]> {
        let mut bits = [0u8; KEY_BYTES];
        (unsafe { libc::ioctl(file.as_raw_fd(), request as _, bits.as_mut_ptr()) } >= 0).then_some(bits)
    }

    fn bit(bits: &[u8], code: u16) -> bool {
        bits.get(code as usize / 8).is_some_and(|b| b & (1 << (code % 8)) != 0)
    }

    /// Every gamepad in `/dev/input` but the virtual ones apps make.
    pub struct Gamepads(Vec<File>);

    impl Gamepads {
        pub fn open() -> Gamepads {
            let Ok(dir) = std::fs::read_dir("/dev/input") else { return Gamepads(Vec::new()) };
            let files = dir
                .flatten()
                .filter(|entry| entry.file_name().to_string_lossy().starts_with("event"))
                .filter_map(|entry| OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC).open(entry.path()).ok())
                .filter(|file| !crate::uinput_broker::is_broker_device_fd(file.as_raw_fd()))
                .filter(|file| bits(file, EVIOCGBIT_KEY).is_some_and(|caps| FACE.iter().any(|&code| bit(&caps, code))))
                .collect();
            Gamepads(files)
        }

        /// Which of [`KEYS`] each one holds down now.
        pub fn down(&self) -> Vec<[bool; KEYS.len()]> {
            self.0.iter().filter_map(|file| bits(file, EVIOCGKEY)).map(|bits| KEYS.map(|(code, _)| bit(&bits, code))).collect()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn down(names: &[&str]) -> [bool; KEYS.len()] {
        KEYS.map(|(_, name)| names.contains(&name))
    }

    #[test]
    fn select_is_where_the_mapping_puts_it() {
        let default = InputConfig::default();
        assert!(presses_select(&default, &down(&["back"])), "BTN_SELECT, by default");
        assert!(presses_select(&default, &down(&["back", "start"])), "with START held too");
        assert!(!presses_select(&default, &down(&["start"])));
        assert!(!presses_select(&default, &down(&[])));
        let moved = InputConfig::parse(r#"{"version":1,"gamepad":{"select":["right_shoulder"]}}"#).unwrap();
        assert!(presses_select(&moved, &down(&["right_shoulder"])));
        assert!(!presses_select(&moved, &down(&["back"])), "a mapping that moves SELECT moves it");
    }
}
