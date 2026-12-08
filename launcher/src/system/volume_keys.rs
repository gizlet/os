use super::{linux::AudioVolume, Level};
use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::{SocketAddr, UnixDatagram};

const FEEDBACK: &[u8] = b"gizlet-launcher-volume";
const EV_KEY: u16 = 1;
const KEY_VOLUMEDOWN: u16 = 114;
const KEY_VOLUMEUP: u16 = 115;

pub fn feedback_socket() -> io::Result<UnixDatagram> {
    let socket = UnixDatagram::bind_addr(&SocketAddr::from_abstract_name(FEEDBACK)?)?;
    socket.set_nonblocking(true)?;
    Ok(socket)
}

pub fn latest_step(socket: &UnixDatagram) -> Option<u8> {
    let mut latest = None;
    let mut packet = [0; 2];
    while let Ok(size) = socket.recv(&mut packet) {
        if size == 1 && packet[0] <= 20 {
            latest = Some(packet[0]);
        }
    }
    latest
}

fn direction(event: &libc::input_event) -> Option<i32> {
    match (event.type_, event.code, event.value) {
        (EV_KEY, KEY_VOLUMEUP, 1 | 2) => Some(1),
        (EV_KEY, KEY_VOLUMEDOWN, 1 | 2) => Some(-1),
        _ => None,
    }
}

fn adjust(mixer: &mut dyn Level, changes: impl Iterator<Item = i32>) -> Result<u8, String> {
    let current = mixer.get().ok_or("cannot read mixer level")?;
    let step = changes.fold((current * 20.0).round() as i32, |step, delta| (step + delta).clamp(0, 20));
    mixer.set(step as f32 / 20.0)?;
    Ok(step as u8)
}

pub fn listen(path: &str) -> io::Result<()> {
    let device = File::open(path)?;
    let sender = UnixDatagram::unbound()?;
    sender.set_nonblocking(true)?;
    let address = SocketAddr::from_abstract_name(FEEDBACK)?;
    let mut mixer = None;
    let mut events: [libc::input_event; 64] = unsafe { std::mem::zeroed() };
    loop {
        let size = unsafe { libc::read(device.as_raw_fd(), events.as_mut_ptr().cast(), std::mem::size_of_val(&events)) };
        if size < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        if size == 0 {
            return Ok(());
        }
        let count = size as usize / std::mem::size_of::<libc::input_event>();
        let mut changes = events[..count].iter().filter_map(direction).peekable();
        if changes.peek().is_none() {
            continue;
        }
        if mixer.is_none() {
            mixer = Some(AudioVolume::detect().map_err(|missing| io::Error::other(format!("mixer: {missing:?}")))?);
        }
        match adjust(mixer.as_mut().unwrap(), changes) {
            Ok(step) => {
                let _ = sender.send_to_addr(&[step], &address);
            }
            Err(error) => eprintln!("volume keys: {error}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn taps_and_repeats_move_only_the_system_volume() {
        struct Mixer(f32);
        impl Level for Mixer {
            fn get(&mut self) -> Option<f32> { Some(self.0) }
            fn set(&mut self, level: f32) -> Result<(), String> {
                self.0 = level;
                Ok(())
            }
        }
        let mut mixer = Mixer(0.452);
        let event = |kind, code, value| {
            let mut event: libc::input_event = unsafe { std::mem::zeroed() };
            event.type_ = kind;
            event.code = code;
            event.value = value;
            event
        };
        let events = [
            event(EV_KEY, KEY_VOLUMEUP, 1), event(EV_KEY, KEY_VOLUMEUP, 2), event(EV_KEY, KEY_VOLUMEUP, 0),
            event(EV_KEY, KEY_VOLUMEDOWN, 1), event(EV_KEY, 116, 1), event(0, KEY_VOLUMEUP, 1),
        ];
        assert_eq!(adjust(&mut mixer, events.iter().filter_map(direction)).unwrap(), 10);
        mixer.0 = 1.0;
        assert_eq!(adjust(&mut mixer, [1, 1, -1].into_iter()).unwrap(), 19);
        mixer.0 = 0.05;
        assert_eq!(adjust(&mut mixer, [-1, -1].into_iter()).unwrap(), 0);
        assert_eq!(mixer.0, 0.0);
        assert_eq!(adjust(&mut mixer, [1].into_iter()).unwrap(), 1);
    }
}
