//! One connection for the busy queue. `playing` lets gizlet-power turn off
//! the screen on idle or the power key, while the CPU and Wi-Fi stay up.

use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::mpsc;
use std::time::Duration;

pub(super) fn hold() -> impl Drop {
    let path = std::env::var_os("GIZLET_POWER_SOCKET").unwrap_or_else(|| "/run/gizlet/power.sock".into());
    start(move || UnixStream::connect(&path), Duration::from_secs(2))
}

struct Lease(mpsc::Sender<()>);

impl Drop for Lease {
    fn drop(&mut self) {
        // Wake the thread immediately, including while waiting to reconnect.
        let _ = self.0.send(());
    }
}

fn start(mut connect: impl FnMut() -> io::Result<UnixStream> + Send + 'static, interval: Duration) -> Lease {
    let (stop, stopped) = mpsc::channel();
    std::thread::spawn(move || {
        let mut lease = None;
        loop {
            if lease.is_none() {
                lease = connect().ok().filter(|s| s.set_nonblocking(true).is_ok());
            }
            if stopped.try_recv().is_ok() {
                break;
            }
            // gizlet-power revokes the lease itself at <=3% on battery. A
            // playing client only receives battery-low. Close on that, EOF
            // or a socket error. `playing` has no ack and is silently ignored
            // while low, so renew even on a healthy connection for recovery
            // after plugging in (including a queue started on low battery).
            if let Some(stream) = &mut lease {
                if !matches!(stream.read(&mut [0; 32]), Err(e) if e.kind() == io::ErrorKind::WouldBlock)
                    || stream.write_all(b"playing\n").is_err()
                {
                    lease = None;
                }
            }
            if stopped.recv_timeout(interval) != Err(mpsc::RecvTimeoutError::Timeout) {
                break;
            }
        }
    });
    Lease(stop)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};

    #[test]
    fn playing_recovers_after_missing_daemon_restart_and_low_battery_and_releases_on_drop() {
        let (tx, rx) = mpsc::channel();
        let mut missing = true;
        let lease = start(
            move || {
                if std::mem::take(&mut missing) {
                    return Err(io::ErrorKind::NotFound.into());
                }
                let (client, server) = UnixStream::pair()?;
                server.set_read_timeout(Some(Duration::from_secs(2)))?;
                tx.send(BufReader::new(server)).unwrap();
                Ok(client)
            },
            Duration::from_millis(20),
        );
        let accept = || {
            let mut peer = rx.recv_timeout(Duration::from_secs(2)).unwrap();
            let mut line = String::new();
            peer.read_line(&mut line).unwrap();
            assert_eq!(line, "playing\n");
            peer
        };
        drop(accept()); // daemon restart
        let mut peer = accept();
        peer.get_mut().write_all(b"battery-low\n").unwrap();
        let mut rest = String::new();
        peer.read_to_string(&mut rest).unwrap(); // old connection ends
        let mut peer = accept();
        let mut renewal = String::new();
        peer.read_line(&mut renewal).unwrap();
        assert_eq!(renewal, "playing\n");
        drop(lease);
        peer.read_to_string(&mut rest).unwrap();
        assert!(rest.lines().all(|request| request == "playing"));
        assert!(matches!(rx.recv_timeout(Duration::from_secs(1)), Err(mpsc::RecvTimeoutError::Disconnected)));
    }
}
