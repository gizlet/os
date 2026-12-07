//! Keeps the handheld awake while files move or programs install: the
//! service holds `awake` on gizlet-power's socket from the first transfer
//! until 30 seconds after the last one ends. The power key still sleeps it.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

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
    last: Option<Instant>,
    lease: Option<std::os::unix::net::UnixStream>,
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
        state.last = Some(Instant::now());
        if state.lease.is_none() && cfg!(feature = "gizlet-os") {
            use std::io::Write;
            if let Ok(mut stream) = std::os::unix::net::UnixStream::connect(SOCKET) {
                if stream.write_all(b"awake\n").is_ok() {
                    state.lease = Some(stream);
                }
            }
        }
    }

    /// Lets go of the lease once nothing ran for [`LINGER`]; called every few seconds.
    pub fn tick(&self) {
        let mut state = self.state.lock().unwrap();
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
        awake.state.lock().unwrap().last = Some(Instant::now() - LINGER);
        awake.tick();
        assert!(!awake.held());
    }
}
