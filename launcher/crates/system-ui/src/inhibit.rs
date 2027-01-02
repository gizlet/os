//! Bridges standard `systemd-logind` sleep/idle inhibitors to `gizlet-power`.
//!
//! Subscribes to `org.freedesktop.login1.Manager.BlockInhibited` via
//! [`gizlet_base::logind::InhibitWatcher`] and holds a matching lease on a
//! dedicated `/run/gizlet/power.sock` connection:
//! - `idle` inhibited (with or without `sleep`) -> `awake` (screen stays on)
//! - `sleep` inhibited only                     -> `inhibit-sleep` (screen may dim/off, no deep sleep)
//! - neither inhibited or D-Bus lost            -> `release` (fail-open)

use gizlet_base::logind::{BlockInhibits, InhibitWatcher};
use gizlet_session::system_ui::proto::Lines;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::{Duration, Instant};

const DBUS_RETRY: Duration = Duration::from_secs(5);
const POWER_RETRY: Duration = Duration::from_secs(2);
const BATTERY_LOW_BACKOFF: Duration = Duration::from_secs(30);

/// Lease level sent to `gizlet-power` for the current `BlockInhibited` state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LeaseKind {
    #[default]
    None,
    InhibitSleep,
    Awake,
}

impl LeaseKind {
    pub fn from_inhibits(inhibits: BlockInhibits) -> Self {
        if inhibits.idle {
            Self::Awake
        } else if inhibits.sleep {
            Self::InhibitSleep
        } else {
            Self::None
        }
    }

    fn wire_line(self) -> &'static [u8] {
        match self {
            Self::None => b"release\n",
            Self::InhibitSleep => b"inhibit-sleep\n",
            Self::Awake => b"awake\n",
        }
    }
}

/// Non-blocking bridge driven from `gizlet-system-ui`'s main `poll()` loop.
pub struct InhibitBridge {
    watcher: Option<InhibitWatcher>,
    dbus_retry_at: Instant,
    power_socket: PathBuf,
    power: Option<UnixStream>,
    power_lines: Lines,
    power_retry_at: Instant,
    desired: LeaseKind,
    sent: Option<LeaseKind>,
    battery_low_until: Option<Instant>,
}

impl InhibitBridge {
    pub fn new(power_socket: PathBuf) -> Self {
        let now = Instant::now();
        Self {
            watcher: None,
            dbus_retry_at: now,
            power_socket,
            power: None,
            power_lines: Lines::default(),
            power_retry_at: now,
            desired: LeaseKind::None,
            sent: None,
            battery_low_until: None,
        }
    }

    /// Creates a bridge over pre-connected test sockets.
    pub fn with_endpoints(
        watcher: InhibitWatcher,
        power: UnixStream,
        power_socket: PathBuf,
    ) -> io::Result<Self> {
        power.set_nonblocking(true)?;
        let now = Instant::now();
        let desired = LeaseKind::from_inhibits(watcher.state());
        Ok(Self {
            watcher: Some(watcher),
            dbus_retry_at: now,
            power_socket,
            power: Some(power),
            power_lines: Lines::default(),
            power_retry_at: now,
            desired,
            sent: None,
            battery_low_until: None,
        })
    }

    pub fn dbus_fd(&self) -> Option<RawFd> {
        self.watcher.as_ref().map(InhibitWatcher::fd)
    }

    pub fn power_fd(&self) -> Option<RawFd> {
        self.power.as_ref().map(AsRawFd::as_raw_fd)
    }

    pub fn desired(&self) -> LeaseKind {
        self.desired
    }

    /// Drains ready D-Bus frames and updates the `gizlet-power` lease.
    pub fn read_dbus(&mut self) {
        let Some(watcher) = self.watcher.as_mut() else {
            return;
        };
        match watcher.read() {
            Ok(Some(inhibits)) => {
                self.desired = LeaseKind::from_inhibits(inhibits);
                if self.desired == LeaseKind::None {
                    self.battery_low_until = None;
                }
                self.sync_power(Instant::now());
            }
            Ok(None) => {}
            Err(err) => self.lose_dbus(&err),
        }
    }

    /// Drains notifications (`battery-low`) or EOF from `gizlet-power`.
    pub fn read_power(&mut self) {
        let Some(stream) = self.power.as_mut() else {
            return;
        };
        let (lines, open) = drain_lines(stream, &mut self.power_lines);
        for line in lines {
            if line == "battery-low" {
                self.sent = Some(LeaseKind::None);
                self.battery_low_until = Some(Instant::now() + BATTERY_LOW_BACKOFF);
            }
        }
        if !open {
            self.drop_power(Instant::now());
        }
    }

    /// Periodic tick: connects or retries D-Bus and `power.sock`, and re-syncs
    /// after a `battery-low` backoff expires.
    pub fn tick(&mut self, now: Instant) {
        if let Some(watcher) = self.watcher.as_mut() {
            if let Err(err) = watcher.tick(now) {
                self.lose_dbus(&err);
            }
        } else if now >= self.dbus_retry_at {
            self.dbus_retry_at = now + DBUS_RETRY;
            match InhibitWatcher::connect() {
                Ok(watcher) => {
                    self.watcher = Some(watcher);
                    self.read_dbus();
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(err) => eprintln!("system ui: logind inhibit: {err}"),
            }
        }
        if self.battery_low_until.is_some_and(|until| now >= until) {
            self.battery_low_until = None;
            if self.desired != LeaseKind::None {
                self.sent = None;
            }
        }
        self.sync_power(now);
    }

    fn lose_dbus(&mut self, err: &io::Error) {
        eprintln!("system ui: logind inhibit: {err}");
        self.watcher = None;
        self.dbus_retry_at = Instant::now() + DBUS_RETRY;
        self.desired = LeaseKind::None;
        self.battery_low_until = None;
        self.sync_power(Instant::now());
    }

    fn drop_power(&mut self, now: Instant) {
        self.power = None;
        self.sent = None;
        self.power_lines = Lines::default();
        self.power_retry_at = now + POWER_RETRY;
    }

    fn sync_power(&mut self, now: Instant) {
        if self.desired != LeaseKind::None && self.battery_low_until.is_some_and(|u| now < u) {
            return;
        }
        if self.power.is_none() {
            if self.desired == LeaseKind::None || now < self.power_retry_at {
                return;
            }
            self.power_retry_at = now + POWER_RETRY;
            let Ok(stream) = UnixStream::connect(&self.power_socket) else {
                return;
            };
            let _ = stream.set_write_timeout(Some(Duration::from_millis(200)));
            if stream.set_nonblocking(true).is_err() {
                return;
            }
            self.power = Some(stream);
            self.power_lines = Lines::default();
            self.sent = None;
        }
        if self.sent == Some(self.desired) {
            return;
        }
        let Some(stream) = self.power.as_mut() else {
            return;
        };
        if stream.write_all(self.desired.wire_line()).is_ok() {
            self.sent = Some(self.desired);
        } else {
            self.drop_power(now);
        }
    }
}

fn drain_lines(stream: &mut UnixStream, lines: &mut Lines) -> (Vec<String>, bool) {
    let mut got = Vec::new();
    let mut buf = [0u8; 512];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => return (got, false),
            Ok(n) => got.extend(lines.push(&buf[..n])),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return (got, true),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return (got, false),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gizlet_base::dbus::{
        decode_message, encode_message, parse_frame_sizes, Connection, Message, MsgType, Value,
    };
    use gizlet_base::logind::{LOGIND_PATH, LOGIND_SERVICE, MANAGER_IFACE};
    use std::io::BufRead;

    struct Bus {
        sock: UnixStream,
        buf: Vec<u8>,
        serial: u32,
    }

    impl Bus {
        fn new(sock: UnixStream) -> Self {
            let mut bus = Self {
                sock,
                buf: Vec::new(),
                serial: 1,
            };
            let mut zero = [0u8; 1];
            bus.sock.read_exact(&mut zero).unwrap();
            assert!(bus.line().starts_with("AUTH EXTERNAL"));
            bus.sock.write_all(b"OK 0123456789abcdef\r\n").unwrap();
            assert_eq!(bus.line(), "BEGIN");
            let hello = bus.read();
            bus.reply(&hello, &[Value::String(":1.5".into())]);
            for _ in 0..2 {
                let m = bus.read();
                assert_eq!(m.member.as_deref(), Some("AddMatch"));
                bus.reply(&m, &[]);
            }
            bus
        }

        fn line(&mut self) -> String {
            let mut chunk = [0u8; 256];
            loop {
                if let Some(pos) = self.buf.windows(2).position(|w| w == b"\r\n") {
                    let line: Vec<u8> = self.buf.drain(..pos + 2).collect();
                    return String::from_utf8_lossy(&line[..pos]).into_owned();
                }
                let n = self.sock.read(&mut chunk).unwrap();
                assert!(n > 0);
                self.buf.extend_from_slice(&chunk[..n]);
            }
        }

        fn read(&mut self) -> Message {
            let mut chunk = [0u8; 4096];
            loop {
                if let Some((total, _)) = parse_frame_sizes(&self.buf).unwrap() {
                    if self.buf.len() >= total {
                        let frame: Vec<u8> = self.buf.drain(..total).collect();
                        return decode_message(&frame, Vec::new()).unwrap();
                    }
                }
                let n = self.sock.read(&mut chunk).unwrap();
                assert!(n > 0);
                self.buf.extend_from_slice(&chunk[..n]);
            }
        }

        fn reply(&mut self, to: &Message, body: &[Value]) {
            self.serial += 1;
            let bytes = encode_message(
                MsgType::MethodReturn,
                0,
                self.serial,
                None,
                None,
                None,
                None,
                Some(to.serial),
                Some(":1.5"),
                body,
                0,
            )
            .unwrap();
            self.sock.write_all(&bytes).unwrap();
        }

        fn emit_block_inhibited(&mut self, val: &str) {
            self.serial += 1;
            let bytes = encode_message(
                MsgType::Signal,
                0,
                self.serial,
                Some(LOGIND_PATH),
                Some("org.freedesktop.DBus.Properties"),
                Some("PropertiesChanged"),
                None,
                None,
                Some(":1.5"),
                &[
                    Value::String(MANAGER_IFACE.into()),
                    Value::dict_bytes(vec![("BlockInhibited", Value::String(val.into()))]),
                    Value::Array("s".into(), Vec::new()),
                ],
                0,
            )
            .unwrap();
            self.sock.write_all(&bytes).unwrap();
        }
    }

    #[test]
    fn maps_inhibits_to_power_socket_leases_and_fails_open_on_disconnect() {
        let (dbus_client, dbus_server) = UnixStream::pair().unwrap();
        let (power_client, power_server) = UnixStream::pair().unwrap();
        let (step_tx, step_rx) = std::sync::mpsc::channel::<()>();
        power_server
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut power_reader = io::BufReader::new(power_server);

        let bus_thread = std::thread::spawn(move || {
            let mut bus = Bus::new(dbus_server);
            let get = bus.read();
            assert_eq!(get.member.as_deref(), Some("Get"));
            assert_eq!(get.destination.as_deref(), Some(LOGIND_SERVICE));
            bus.reply(&get, &[Value::Variant(Box::new(Value::String("sleep".into())))]);
            step_rx.recv().unwrap();

            bus.emit_block_inhibited("idle:sleep");
            step_rx.recv().unwrap();

            bus.emit_block_inhibited("");
            step_rx.recv().unwrap();

            bus.emit_block_inhibited("sleep");
            step_rx.recv().unwrap();

            // Drop D-Bus server after sleep -> bridge must fail-open to release.
            drop(bus);
        });

        let conn = Connection::from_stream(dbus_client, false).unwrap();
        let watcher = InhibitWatcher::with_connection(conn).unwrap();
        let mut bridge =
            InhibitBridge::with_endpoints(watcher, power_client, PathBuf::from("/nonexistent"))
                .unwrap();

        let mut read_next = |bridge: &mut InhibitBridge| -> String {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                assert!(Instant::now() < deadline, "timed out waiting for power line");
                if let Some(fd) = bridge.dbus_fd() {
                    let mut pfd = libc::pollfd {
                        fd,
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    if unsafe { libc::poll(&mut pfd, 1, 20) } > 0 && pfd.revents != 0 {
                        bridge.read_dbus();
                    }
                }
                let mut pfd = libc::pollfd {
                    fd: power_reader.get_ref().as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                if unsafe { libc::poll(&mut pfd, 1, 10) } > 0 {
                    let mut line = String::new();
                    if power_reader.read_line(&mut line).unwrap() > 0 {
                        return line;
                    }
                }
            }
        };

        assert_eq!(read_next(&mut bridge), "inhibit-sleep\n");
        step_tx.send(()).unwrap();
        assert_eq!(read_next(&mut bridge), "awake\n");
        step_tx.send(()).unwrap();
        assert_eq!(read_next(&mut bridge), "release\n");
        step_tx.send(()).unwrap();
        assert_eq!(read_next(&mut bridge), "inhibit-sleep\n");
        step_tx.send(()).unwrap();
        assert_eq!(read_next(&mut bridge), "release\n");

        assert_eq!(bridge.desired(), LeaseKind::None);
        assert!(bridge.dbus_fd().is_none());
        bus_thread.join().unwrap();
    }

    #[test]
    fn battery_low_backs_off_then_resyncs_when_recovered() {
        let (dbus_client, dbus_server) = UnixStream::pair().unwrap();
        let (power_client, mut power_server) = UnixStream::pair().unwrap();
        power_server
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();

        let bus_thread = std::thread::spawn(move || {
            let mut bus = Bus::new(dbus_server);
            let get = bus.read();
            bus.reply(&get, &[Value::Variant(Box::new(Value::String("sleep".into())))]);
            bus
        });

        let conn = Connection::from_stream(dbus_client, false).unwrap();
        let watcher = InhibitWatcher::with_connection(conn).unwrap();
        let mut bridge =
            InhibitBridge::with_endpoints(watcher, power_client, PathBuf::from("/nonexistent"))
                .unwrap();

        // Wait for initial inhibit-sleep.
        let deadline = Instant::now() + Duration::from_secs(5);
        while bridge.desired() != LeaseKind::InhibitSleep {
            assert!(Instant::now() < deadline);
            if let Some(fd) = bridge.dbus_fd() {
                let mut pfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
                if unsafe { libc::poll(&mut pfd, 1, 20) } > 0 {
                    bridge.read_dbus();
                }
            }
        }
        let mut reader = io::BufReader::new(power_server.try_clone().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert_eq!(line, "inhibit-sleep\n");

        // gizlet-power revokes leases due to low battery.
        power_server.write_all(b"battery-low\n").unwrap();
        let mut pfd = libc::pollfd {
            fd: bridge.power_fd().unwrap(),
            events: libc::POLLIN,
            revents: 0,
        };
        assert!(unsafe { libc::poll(&mut pfd, 1, 1000) } > 0);
        bridge.read_power();

        // Immediate tick during backoff must not spam power.sock.
        bridge.tick(Instant::now());
        let mut pfd_srv = libc::pollfd {
            fd: power_server.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        assert_eq!(unsafe { libc::poll(&mut pfd_srv, 1, 20) }, 0);

        // Once backoff expires, bridge re-asserts inhibit-sleep cleanly.
        bridge.tick(Instant::now() + BATTERY_LOW_BACKOFF + Duration::from_secs(1));
        line.clear();
        reader.read_line(&mut line).unwrap();
        assert_eq!(line, "inhibit-sleep\n");

        drop(bridge);
        let bus = bus_thread.join().unwrap();
        drop(bus);
    }
}
