//! Keeps the handheld awake while files move or programs install: the
//! service holds `awake` on gizlet-power's socket from the first transfer
//! until 30 seconds after the last one ends. The power key still sleeps it.

use gizlet_base::network::BootInstant;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const SOCKET: &str = "/run/gizlet/power.sock";
/// How long the lease outlives the last transfer.
pub const LINGER: Duration = Duration::from_secs(30);

#[derive(Default)]
pub struct Awake {
    busy: AtomicUsize,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    last: Option<BootInstant>,
    lease: Option<std::os::unix::net::UnixStream>,
}

impl State {
    /// Drops the lease socket if `gizlet-power` revoked it (`battery-low`) or closed it.
    fn check_revoked(&mut self) {
        let Some(stream) = self.lease.as_mut() else { return };
        let mut buf = [0u8; 64];
        loop {
            match stream.read(&mut buf) {
                Ok(0) => {
                    self.lease = None;
                    return;
                }
                Ok(n) => {
                    if std::str::from_utf8(&buf[..n]).is_ok_and(|s| s.contains("battery-low")) {
                        self.lease = None;
                        return;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return,
                Err(_) => {
                    self.lease = None;
                    return;
                }
            }
        }
    }
}

/// Held while something runs; the handheld may sleep [`LINGER`] after the last is dropped.
pub struct Busy(Arc<Awake>);

impl Drop for Busy {
    fn drop(&mut self) {
        self.0.touch();
        self.0.busy.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Awake {
    /// Something runs until the guard is dropped.
    pub fn hold(self: &Arc<Self>) -> Busy {
        self.busy.fetch_add(1, Ordering::SeqCst);
        self.touch();
        Busy(self.clone())
    }

    /// Something happened: a chunk arrived, a block went out.
    pub fn touch(&self) {
        let mut state = self.state.lock().unwrap();
        state.last = Some(BootInstant::now());
        state.check_revoked();
        if state.lease.is_none() && cfg!(feature = "gizlet-os") {
            if let Ok(mut stream) = std::os::unix::net::UnixStream::connect(SOCKET) {
                let _ = stream.set_nonblocking(true);
                if stream.write_all(b"awake\n").is_ok() {
                    state.lease = Some(stream);
                }
            }
        }
    }

    /// Lets go of the lease once nothing ran for [`LINGER`]; called every few seconds.
    pub fn tick(&self) {
        let mut state = self.state.lock().unwrap();
        state.check_revoked();
        let idle = self.busy.load(Ordering::SeqCst) == 0 && state.last.is_none_or(|at| at.elapsed() >= LINGER);
        if idle {
            state.lease = None;
        }
    }

    #[cfg(test)]
    pub fn held(&self) -> bool {
        self.busy.load(Ordering::SeqCst) > 0 || self.state.lock().unwrap().last.is_some_and(|at| at.elapsed() < LINGER)
    }
}

/// Non-blocking subscriber to `gizlet-power`'s `watch-screen` notifications
/// (`screen-off` / `screen-on`), with automatic throttled reconnect.
pub struct ScreenWatch {
    path: std::path::PathBuf,
    stream: Option<std::os::unix::net::UnixStream>,
    buf: String,
    retry_at: Option<BootInstant>,
    pub screen_off: bool,
}

impl ScreenWatch {
    pub fn connect_default() -> Self {
        let path = std::env::var_os("GIZLET_POWER_SOCKET")
            .filter(|v| !v.is_empty())
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from(SOCKET));
        let mut watch = Self {
            path,
            stream: None,
            buf: String::new(),
            retry_at: None,
            screen_off: false,
        };
        watch.connect(true);
        watch
    }

    pub fn raw_fd(&self) -> Option<std::os::fd::RawFd> {
        use std::os::fd::AsRawFd;
        self.stream.as_ref().map(|s| s.as_raw_fd())
    }

    pub fn reconnect_if_needed(&mut self) {
        if self.stream.is_some() {
            return;
        }
        if self.retry_at.is_some_and(|at| BootInstant::now() < at) {
            return;
        }
        self.connect(false);
    }

    fn connect(&mut self, probe_initial: bool) {
        self.retry_at = Some(BootInstant::now() + Duration::from_secs(2));
        let Ok(mut stream) = std::os::unix::net::UnixStream::connect(&self.path) else {
            self.screen_off = false;
            return;
        };
        let _ = stream.set_write_timeout(Some(Duration::from_millis(200)));
        if stream.write_all(b"watch-screen\n").is_err() {
            self.screen_off = false;
            return;
        }
        self.buf.clear();
        if probe_initial {
            let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
            let mut tmp = [0u8; 256];
            if let Ok(n) = stream.read(&mut tmp) {
                if n == 0 {
                    self.screen_off = false;
                    return;
                }
                self.consume_bytes(&tmp[..n]);
            }
            let _ = stream.set_read_timeout(None);
        }
        if stream.set_nonblocking(true).is_ok() {
            self.stream = Some(stream);
        } else {
            self.screen_off = false;
        }
    }

    fn consume_bytes(&mut self, bytes: &[u8]) -> Option<bool> {
        self.buf.push_str(&String::from_utf8_lossy(bytes));
        if self.buf.len() > 4096 {
            self.buf.clear();
            return None;
        }
        let mut latest = None;
        while let Some(pos) = self.buf.find('\n') {
            let line = self.buf[..pos].trim();
            match line {
                "screen-off" => {
                    self.screen_off = true;
                    latest = Some(true);
                }
                "screen-on" => {
                    self.screen_off = false;
                    latest = Some(false);
                }
                _ => {}
            }
            self.buf.drain(..=pos);
        }
        latest
    }

    /// Drains any pending `screen-off` / `screen-on` lines.
    /// Returns `Some(screen_off)` when a screen-state transition occurred.
    pub fn poll_read(&mut self) -> Option<bool> {
        let was_off = self.screen_off;
        let mut tmp = [0u8; 256];
        let mut disconnected = false;
        let mut latest = None;
        loop {
            let res = match self.stream.as_mut() {
                Some(s) => s.read(&mut tmp),
                None => return None,
            };
            match res {
                Ok(0) => {
                    disconnected = true;
                    break;
                }
                Ok(n) => {
                    if let Some(state) = self.consume_bytes(&tmp[..n]) {
                        latest = Some(state);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => {
                    disconnected = true;
                    break;
                }
            }
        }
        if disconnected {
            self.stream = None;
            self.buf.clear();
            self.screen_off = false;
            return was_off.then_some(false);
        }
        latest
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_guard_keeps_it_held_and_it_lingers_after() {
        let awake = Arc::new(Awake::default());
        assert!(!awake.held());
        let busy = awake.hold();
        assert!(awake.held());
        drop(busy);
        assert!(awake.held(), "for thirty seconds more");
        awake.state.lock().unwrap().last = Some(BootInstant::now() - LINGER);
        awake.tick();
        assert!(!awake.held());
    }

    #[test]
    fn screen_watch_tracks_screen_off_and_fails_open_on_disconnect() {
        let sock = std::env::temp_dir().join(format!("gizlet-screen-watch-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&sock);
        let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut req = [0u8; 32];
            let n = conn.read(&mut req).unwrap();
            assert_eq!(&req[..n], b"watch-screen\n");
            conn.write_all(b"screen-off\n").unwrap();
            std::thread::sleep(Duration::from_millis(50));
            conn.write_all(b"screen-on\n").unwrap();
            std::thread::sleep(Duration::from_millis(50));
            conn.write_all(b"screen-off\n").unwrap();
        });
        let mut watch = ScreenWatch {
            path: sock.clone(),
            stream: None,
            buf: String::new(),
            retry_at: None,
            screen_off: false,
        };
        watch.connect(true);
        assert!(watch.screen_off);
        std::thread::sleep(Duration::from_millis(80));
        assert_eq!(watch.poll_read(), Some(false));
        assert!(!watch.screen_off);
        std::thread::sleep(Duration::from_millis(80));
        let _ = server.join();
        // Server sent screen-off then closed: poll_read drains screen-off and fails open on EOF.
        let _ = watch.poll_read();
        assert!(!watch.screen_off);
        assert!(watch.raw_fd().is_none());
        let _ = std::fs::remove_file(&sock);
    }
}
