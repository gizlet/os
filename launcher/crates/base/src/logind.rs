//! Pure-Rust `systemd-logind` (`org.freedesktop.login1`) D-Bus clients.
//!
//! Built on [`crate::dbus`] with zero external crate dependencies:
//! - [`InhibitWatcher`] observes `org.freedesktop.login1.Manager.BlockInhibited`
//!   so `gizlet-system-ui` can bridge standard `systemd-inhibit` locks to
//!   `gizlet-power`.
//! - [`SshInhibitor`] watches `systemd-logind` sessions (`Service == "sshd"`,
//!   `Remote == true`, `State` in `{"active", "online"}`) and holds a standard
//!   `Inhibit("sleep", "sshd", ...)` lock fd while any SSH session is active.

use crate::dbus::{self, Connection, Message, MsgType, Value, NO_AUTO_START};
use std::collections::{HashMap, HashSet};
use std::io;
use std::os::fd::{OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub const LOGIND_SERVICE: &str = "org.freedesktop.login1";
pub const LOGIND_PATH: &str = "/org/freedesktop/login1";
pub const MANAGER_IFACE: &str = "org.freedesktop.login1.Manager";
pub const SESSION_IFACE: &str = "org.freedesktop.login1.Session";
const PROPERTIES_IFACE: &str = "org.freedesktop.DBus.Properties";
const DBUS_IFACE: &str = "org.freedesktop.DBus";

const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const RESCAN_EVERY: Duration = Duration::from_secs(30);
const INHIBIT_RETRY_EVERY: Duration = Duration::from_secs(5);
const SESSION_REFRESH_EVERY: Duration = Duration::from_secs(5);

/// Active `block`-mode sleep/idle inhibitor locks reported by `systemd-logind`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BlockInhibits {
    pub idle: bool,
    pub sleep: bool,
}

/// Parses `org.freedesktop.login1.Manager.BlockInhibited` (colon-separated
/// lock kinds such as `""`, `"sleep"`, `"idle:sleep"`, `"handle-power-key"`).
pub fn parse_block_inhibited(raw: &str) -> BlockInhibits {
    let mut out = BlockInhibits::default();
    for token in raw.split(':') {
        match token {
            "idle" => out.idle = true,
            "sleep" => out.sleep = true,
            _ => {}
        }
    }
    out
}

fn connect_system(negotiate_unix_fd: bool) -> io::Result<Connection> {
    let stream = UnixStream::connect(dbus::system_bus_socket_path())?;
    stream.set_read_timeout(Some(CONNECT_TIMEOUT))?;
    stream.set_write_timeout(Some(CONNECT_TIMEOUT))?;
    Connection::from_stream(stream, negotiate_unix_fd)
}

/// Event-driven watcher for `org.freedesktop.login1.Manager.BlockInhibited`.
pub struct InhibitWatcher {
    conn: Connection,
    state: BlockInhibits,
    synced: bool,
    pending_get: Option<u32>,
    rescan_at: Instant,
}

impl InhibitWatcher {
    /// Connects to the system D-Bus and queries the current `BlockInhibited`.
    pub fn connect() -> io::Result<Self> {
        Self::with_connection(connect_system(false)?)
    }

    /// Attaches the watcher to an already-authenticated D-Bus [`Connection`].
    pub fn with_connection(mut conn: Connection) -> io::Result<Self> {
        conn.add_match(&format!(
            "type='signal',sender='{LOGIND_SERVICE}',path='{LOGIND_PATH}',interface='{PROPERTIES_IFACE}',member='PropertiesChanged',arg0='{MANAGER_IFACE}'"
        ))?;
        conn.add_match(&format!(
            "type='signal',sender='{DBUS_IFACE}',interface='{DBUS_IFACE}',member='NameOwnerChanged',arg0='{LOGIND_SERVICE}'"
        ))?;
        let mut watcher = Self {
            conn,
            state: BlockInhibits::default(),
            synced: false,
            pending_get: None,
            rescan_at: Instant::now() + RESCAN_EVERY,
        };
        watcher.query_block_inhibited()?;
        Ok(watcher)
    }

    pub fn fd(&self) -> RawFd {
        self.conn.raw_fd()
    }

    pub fn state(&self) -> BlockInhibits {
        self.state
    }

    /// Retries the initial query periodically if `systemd-logind` was not yet
    /// available when the watcher connected.
    pub fn tick(&mut self, now: Instant) -> io::Result<()> {
        if !self.synced && now >= self.rescan_at && self.pending_get.is_none() {
            self.rescan_at = now + RESCAN_EVERY;
            self.query_block_inhibited()?;
        }
        Ok(())
    }

    /// Drains pending D-Bus frames. Returns `Some(state)` whenever [`Self::state`]
    /// changed during this call.
    pub fn read(&mut self) -> io::Result<Option<BlockInhibits>> {
        let before = self.state;
        while let Some(msg) = self.conn.try_next_message(0)? {
            match msg.msg_type {
                MsgType::MethodReturn | MsgType::Error => self.handle_reply(&msg),
                MsgType::Signal => self.handle_signal(&msg)?,
                MsgType::MethodCall => {}
            }
        }
        Ok((self.state != before).then_some(self.state))
    }

    fn query_block_inhibited(&mut self) -> io::Result<()> {
        let serial = self.conn.send_call_with_flags(
            NO_AUTO_START,
            LOGIND_SERVICE,
            LOGIND_PATH,
            PROPERTIES_IFACE,
            "Get",
            vec![
                Value::String(MANAGER_IFACE.into()),
                Value::String("BlockInhibited".into()),
            ],
        )?;
        self.pending_get = Some(serial);
        Ok(())
    }

    fn handle_reply(&mut self, msg: &Message) {
        if msg.reply_serial != self.pending_get {
            return;
        }
        self.pending_get = None;
        if msg.msg_type == MsgType::Error {
            self.synced = false;
            self.state = BlockInhibits::default();
            return;
        }
        if let Some(raw) = msg.body.first().and_then(Value::as_str) {
            self.state = parse_block_inhibited(raw);
            self.synced = true;
        }
    }

    fn handle_signal(&mut self, msg: &Message) -> io::Result<()> {
        match (msg.interface.as_deref(), msg.member.as_deref()) {
            (Some(PROPERTIES_IFACE), Some("PropertiesChanged"))
                if msg.path.as_deref() == Some(LOGIND_PATH)
                    && msg.body.first().and_then(Value::as_str) == Some(MANAGER_IFACE) =>
            {
                if let Some(raw) = msg
                    .body
                    .get(1)
                    .and_then(|changed| changed.dict_get("BlockInhibited"))
                    .and_then(Value::as_str)
                {
                    self.state = parse_block_inhibited(raw);
                    self.synced = true;
                } else if invalidated_contains(msg.body.get(2), "BlockInhibited")
                    && self.pending_get.is_none()
                {
                    self.query_block_inhibited()?;
                }
            }
            (Some(DBUS_IFACE), Some("NameOwnerChanged"))
                if msg.body.first().and_then(Value::as_str) == Some(LOGIND_SERVICE) =>
            {
                self.pending_get = None;
                self.synced = false;
                self.state = BlockInhibits::default();
                let new_owner = msg.body.get(2).and_then(Value::as_str).unwrap_or_default();
                if !new_owner.is_empty() {
                    self.query_block_inhibited()?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}

enum SshPending {
    ListSessions,
    InspectSession(String),
    CheckState(String),
    AcquireInhibit,
}

/// Companion client for `ssh.service` (`gizlet-ssh-inhibit.service`).
///
/// Tracks active remote `sshd` sessions registered with `systemd-logind` via
/// `pam_systemd` and holds a standard `Inhibit("sleep", "sshd", ..., "block")`
/// lock file descriptor while at least one session is open.
pub struct SshInhibitor {
    conn: Connection,
    known_sessions: HashSet<String>,
    ssh_sessions: HashSet<String>,
    active_ssh_sessions: HashSet<String>,
    pending: HashMap<u32, SshPending>,
    inhibit_fd: Option<OwnedFd>,
    inhibit_in_flight: bool,
    synced: bool,
    rescan_at: Instant,
    inhibit_retry_at: Option<Instant>,
    session_refresh_at: Option<Instant>,
}

impl SshInhibitor {
    /// Connects to the system D-Bus with Unix FD passing negotiated.
    pub fn connect() -> io::Result<Self> {
        Self::with_connection(connect_system(true)?)
    }

    /// Attaches the inhibitor to an authenticated D-Bus [`Connection`] that
    /// has Unix FD passing negotiated (`SCM_RIGHTS`).
    pub fn with_connection(mut conn: Connection) -> io::Result<Self> {
        if !conn.unix_fd_enabled() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "system D-Bus does not support Unix FD passing",
            ));
        }
        conn.add_match(&format!(
            "type='signal',sender='{LOGIND_SERVICE}',path='{LOGIND_PATH}',interface='{MANAGER_IFACE}',member='SessionNew'"
        ))?;
        conn.add_match(&format!(
            "type='signal',sender='{LOGIND_SERVICE}',path='{LOGIND_PATH}',interface='{MANAGER_IFACE}',member='SessionRemoved'"
        ))?;
        conn.add_match(&format!(
            "type='signal',sender='{LOGIND_SERVICE}',interface='{PROPERTIES_IFACE}',member='PropertiesChanged',arg0='{SESSION_IFACE}'"
        ))?;
        conn.add_match(&format!(
            "type='signal',sender='{DBUS_IFACE}',interface='{DBUS_IFACE}',member='NameOwnerChanged',arg0='{LOGIND_SERVICE}'"
        ))?;
        let mut inhibitor = Self {
            conn,
            known_sessions: HashSet::new(),
            ssh_sessions: HashSet::new(),
            active_ssh_sessions: HashSet::new(),
            pending: HashMap::new(),
            inhibit_fd: None,
            inhibit_in_flight: false,
            synced: false,
            rescan_at: Instant::now() + RESCAN_EVERY,
            inhibit_retry_at: None,
            session_refresh_at: None,
        };
        inhibitor.list_sessions()?;
        Ok(inhibitor)
    }

    pub fn fd(&self) -> RawFd {
        self.conn.raw_fd()
    }

    pub fn has_lock(&self) -> bool {
        self.inhibit_fd.is_some()
    }

    pub fn active_sessions(&self) -> usize {
        self.active_ssh_sessions.len()
    }

    /// Periodic maintenance: retries initial `ListSessions` or failed `Inhibit`
    /// calls after transient `systemd-logind` errors, and refreshes `State` for
    /// active SSH sessions so silent `"closing"` transitions (e.g. lingering
    /// `nohup` children, for which `systemd-logind` does not emit
    /// `PropertiesChanged("State")`) release the lock promptly.
    pub fn tick(&mut self, now: Instant) -> io::Result<()> {
        if !self.synced
            && now >= self.rescan_at
            && !self.pending.values().any(|p| matches!(p, SshPending::ListSessions))
        {
            self.rescan_at = now + RESCAN_EVERY;
            self.list_sessions()?;
        }
        if self.inhibit_retry_at.is_some_and(|at| now >= at) {
            self.inhibit_retry_at = None;
            self.reconcile_lock()?;
        }
        if self.active_ssh_sessions.is_empty() {
            self.session_refresh_at = None;
        } else if self.session_refresh_at.is_none_or(|at| now >= at) {
            self.session_refresh_at = Some(now + SESSION_REFRESH_EVERY);
            let paths: Vec<String> = self.active_ssh_sessions.iter().cloned().collect();
            for path in paths {
                self.check_session_state(&path)?;
            }
        }
        Ok(())
    }

    /// Drains all ready D-Bus frames and reconciles the `sleep` inhibitor lock.
    pub fn read(&mut self) -> io::Result<()> {
        while let Some(msg) = self.conn.try_next_message(0)? {
            match msg.msg_type {
                MsgType::MethodReturn | MsgType::Error => self.handle_reply(msg)?,
                MsgType::Signal => self.handle_signal(&msg)?,
                MsgType::MethodCall => {}
            }
        }
        Ok(())
    }

    fn list_sessions(&mut self) -> io::Result<()> {
        let serial = self.conn.send_call_with_flags(
            NO_AUTO_START,
            LOGIND_SERVICE,
            LOGIND_PATH,
            MANAGER_IFACE,
            "ListSessions",
            Vec::new(),
        )?;
        self.pending.insert(serial, SshPending::ListSessions);
        Ok(())
    }

    fn inspect_session(&mut self, path: &str) -> io::Result<()> {
        if self
            .pending
            .values()
            .any(|p| matches!(p, SshPending::InspectSession(existing) if existing == path))
        {
            return Ok(());
        }
        let serial = self.conn.send_call_with_flags(
            NO_AUTO_START,
            LOGIND_SERVICE,
            path,
            PROPERTIES_IFACE,
            "GetAll",
            vec![Value::String(SESSION_IFACE.into())],
        )?;
        self.pending
            .insert(serial, SshPending::InspectSession(path.to_owned()));
        Ok(())
    }

    fn check_session_state(&mut self, path: &str) -> io::Result<()> {
        if self.pending.values().any(|p| {
            matches!(
                p,
                SshPending::InspectSession(existing) | SshPending::CheckState(existing)
                    if existing == path
            )
        }) {
            return Ok(());
        }
        let serial = self.conn.send_call_with_flags(
            NO_AUTO_START,
            LOGIND_SERVICE,
            path,
            PROPERTIES_IFACE,
            "Get",
            vec![
                Value::String(SESSION_IFACE.into()),
                Value::String("State".into()),
            ],
        )?;
        self.pending
            .insert(serial, SshPending::CheckState(path.to_owned()));
        Ok(())
    }

    fn reconcile_lock(&mut self) -> io::Result<()> {
        if self.active_ssh_sessions.is_empty() {
            self.inhibit_fd = None;
            self.inhibit_retry_at = None;
            self.session_refresh_at = None;
            return Ok(());
        }
        if self.session_refresh_at.is_none() {
            self.session_refresh_at = Some(Instant::now() + SESSION_REFRESH_EVERY);
        }
        if self.inhibit_fd.is_some() || self.inhibit_in_flight || self.inhibit_retry_at.is_some() {
            return Ok(());
        }
        let serial = self.conn.send_call_with_flags(
            NO_AUTO_START,
            LOGIND_SERVICE,
            LOGIND_PATH,
            MANAGER_IFACE,
            "Inhibit",
            vec![
                Value::String("sleep".into()),
                Value::String("sshd".into()),
                Value::String("Active SSH session".into()),
                Value::String("block".into()),
            ],
        )?;
        self.inhibit_in_flight = true;
        self.pending.insert(serial, SshPending::AcquireInhibit);
        Ok(())
    }

    fn handle_reply(&mut self, mut msg: Message) -> io::Result<()> {
        let Some(pending) = msg.reply_serial.and_then(|s| self.pending.remove(&s)) else {
            return Ok(());
        };
        let failed = msg.msg_type == MsgType::Error;
        match pending {
            SshPending::ListSessions => {
                if failed {
                    self.synced = false;
                    return Ok(());
                }
                self.synced = true;
                for path in session_paths(msg.body.first()) {
                    if self.known_sessions.insert(path.clone()) {
                        self.inspect_session(&path)?;
                    }
                }
            }
            SshPending::InspectSession(path) => {
                if failed || !self.known_sessions.contains(&path) {
                    return Ok(());
                }
                let Some(props) = msg.body.first() else {
                    return Ok(());
                };
                let service = props.dict_get("Service").and_then(Value::as_str);
                let remote = props.dict_get("Remote").and_then(Value::as_bool);
                let state = props.dict_get("State").and_then(Value::as_str);
                if matches!(service, Some("sshd" | "sshd-session")) && remote == Some(true) {
                    self.ssh_sessions.insert(path.clone());
                    if state.is_some_and(is_active_session_state) {
                        self.active_ssh_sessions.insert(path);
                    } else {
                        self.active_ssh_sessions.remove(&path);
                    }
                    self.reconcile_lock()?;
                }
            }
            SshPending::CheckState(path) => {
                if !self.known_sessions.contains(&path) {
                    return Ok(());
                }
                let still_active = !failed
                    && msg
                        .body
                        .first()
                        .and_then(Value::as_str)
                        .is_some_and(is_active_session_state);
                if !still_active && self.active_ssh_sessions.remove(&path) {
                    self.reconcile_lock()?;
                }
            }
            SshPending::AcquireInhibit => {
                self.inhibit_in_flight = false;
                if failed {
                    let detail = msg
                        .body
                        .first()
                        .and_then(Value::as_str)
                        .unwrap_or("Inhibit failed");
                    eprintln!("gizlet-ssh-inhibit: logind Inhibit error: {detail}");
                    if !self.active_ssh_sessions.is_empty() {
                        self.inhibit_retry_at = Some(Instant::now() + INHIBIT_RETRY_EVERY);
                    }
                    return Ok(());
                }
                let fd = msg
                    .body
                    .first()
                    .and_then(Value::as_fd_index)
                    .and_then(|idx| msg.take_fd(idx).ok());
                if !self.active_ssh_sessions.is_empty() {
                    if let Some(fd) = fd {
                        self.inhibit_fd = Some(fd);
                    } else {
                        self.inhibit_retry_at = Some(Instant::now() + INHIBIT_RETRY_EVERY);
                    }
                }
                // If all sessions ended while AcquireInhibit was in flight, `fd`
                // drops immediately here, releasing the lock cleanly.
            }
        }
        Ok(())
    }

    fn handle_signal(&mut self, msg: &Message) -> io::Result<()> {
        match (msg.interface.as_deref(), msg.member.as_deref()) {
            (Some(MANAGER_IFACE), Some("SessionNew")) => {
                if let Some(path) = msg.body.get(1).and_then(Value::as_str) {
                    let path = path.to_owned();
                    self.known_sessions.insert(path.clone());
                    self.inspect_session(&path)?;
                }
            }
            (Some(MANAGER_IFACE), Some("SessionRemoved")) => {
                if let Some(path) = msg.body.get(1).and_then(Value::as_str) {
                    self.known_sessions.remove(path);
                    self.ssh_sessions.remove(path);
                    if self.active_ssh_sessions.remove(path) {
                        self.reconcile_lock()?;
                    }
                }
            }
            (Some(PROPERTIES_IFACE), Some("PropertiesChanged"))
                if msg.body.first().and_then(Value::as_str) == Some(SESSION_IFACE) =>
            {
                let Some(path) = msg.path.as_deref() else {
                    return Ok(());
                };
                if !self.known_sessions.contains(path) {
                    return Ok(());
                }
                if let Some(state) = msg
                    .body
                    .get(1)
                    .and_then(|changed| changed.dict_get("State"))
                    .and_then(Value::as_str)
                {
                    if is_active_session_state(state) {
                        if self.ssh_sessions.contains(path) {
                            if self.active_ssh_sessions.insert(path.to_owned()) {
                                self.reconcile_lock()?;
                            }
                        } else {
                            self.inspect_session(path)?;
                        }
                    } else if self.active_ssh_sessions.remove(path) {
                        self.reconcile_lock()?;
                    }
                } else if invalidated_contains(msg.body.get(2), "State") {
                    self.inspect_session(path)?;
                }
            }
            (Some(DBUS_IFACE), Some("NameOwnerChanged"))
                if msg.body.first().and_then(Value::as_str) == Some(LOGIND_SERVICE) =>
            {
                self.known_sessions.clear();
                self.ssh_sessions.clear();
                self.active_ssh_sessions.clear();
                self.pending.clear();
                self.inhibit_fd = None;
                self.inhibit_in_flight = false;
                self.inhibit_retry_at = None;
                self.session_refresh_at = None;
                self.synced = false;
                let new_owner = msg.body.get(2).and_then(Value::as_str).unwrap_or_default();
                if !new_owner.is_empty() {
                    self.list_sessions()?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}

/// Whether a `systemd-logind` session state represents a live session.
///
/// `systemd-logind` emits `SessionNew` while `session-N.scope` is still
/// starting (`State == "opening"`) and transitions to `"online"`/`"active"`
/// without emitting `PropertiesChanged("State")`. Only `"closing"` means the
/// SSH session itself has logged out.
fn is_active_session_state(state: &str) -> bool {
    matches!(state, "opening" | "active" | "online")
}

fn invalidated_contains(val: Option<&Value>, prop: &str) -> bool {
    match val.map(Value::unwrap_variant) {
        Some(Value::Array(_, items)) => items.iter().any(|v| v.as_str() == Some(prop)),
        _ => false,
    }
}

fn session_paths(val: Option<&Value>) -> Vec<String> {
    let Some(Value::Array(_, items)) = val.map(Value::unwrap_variant) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| match item {
            Value::Struct(fields) => fields.get(4).and_then(Value::as_str).map(str::to_owned),
            _ => None,
        })
        .collect()
}

static SSH_INHIBIT_STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_ssh_inhibit_signal(_sig: libc::c_int) {
    SSH_INHIBIT_STOP.store(true, Ordering::Release);
}

fn install_ssh_inhibit_signals() {
    SSH_INHIBIT_STOP.store(false, Ordering::Release);
    unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = handle_ssh_inhibit_signal as *const () as usize;
        libc::sigemptyset(&mut sa.sa_mask);
        sa.sa_flags = 0;
        libc::sigaction(libc::SIGTERM, &sa, std::ptr::null_mut());
        libc::sigaction(libc::SIGINT, &sa, std::ptr::null_mut());
    }
}

/// Runs the `gizlet-ssh-inhibit.service` event loop until `SIGTERM`/`SIGINT`.
///
/// Reconnects automatically if the system D-Bus restarts; dropping
/// [`SshInhibitor`] on exit closes the `logind` inhibitor pipe fd cleanly.
pub fn run_ssh_inhibit() -> io::Result<()> {
    const RECONNECT_BACKOFF: Duration = Duration::from_secs(2);
    const POLL_MS: i32 = 1000;

    install_ssh_inhibit_signals();
    while !SSH_INHIBIT_STOP.load(Ordering::Acquire) {
        let mut inhibitor = match SshInhibitor::connect() {
            Ok(i) => i,
            Err(err) => {
                if err.kind() != io::ErrorKind::NotFound {
                    eprintln!("gizlet-ssh-inhibit: cannot connect to system D-Bus: {err}");
                }
                sleep_interruptible(RECONNECT_BACKOFF);
                continue;
            }
        };
        if let Err(err) = inhibitor.read() {
            eprintln!("gizlet-ssh-inhibit: D-Bus read error: {err}");
            sleep_interruptible(RECONNECT_BACKOFF);
            continue;
        }
        while !SSH_INHIBIT_STOP.load(Ordering::Acquire) {
            let mut pfd = libc::pollfd {
                fd: inhibitor.fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let rc = unsafe { libc::poll(&mut pfd, 1, POLL_MS) };
            if rc < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                eprintln!("gizlet-ssh-inhibit: poll failed: {err}");
                break;
            }
            if rc > 0 && pfd.revents != 0 {
                if let Err(err) = inhibitor.read() {
                    eprintln!("gizlet-ssh-inhibit: D-Bus lost: {err}");
                    break;
                }
            }
            if let Err(err) = inhibitor.tick(Instant::now()) {
                eprintln!("gizlet-ssh-inhibit: D-Bus tick error: {err}");
                break;
            }
        }
        drop(inhibitor);
        if !SSH_INHIBIT_STOP.load(Ordering::Acquire) {
            sleep_interruptible(RECONNECT_BACKOFF);
        }
    }
    Ok(())
}

fn sleep_interruptible(dur: Duration) {
    let deadline = Instant::now() + dur;
    while !SSH_INHIBIT_STOP.load(Ordering::Acquire) {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            break;
        }
        let ms = rem.as_millis().min(200) as i32;
        let _ = unsafe { libc::poll(std::ptr::null_mut(), 0, ms) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dbus::{decode_message, encode_message, parse_frame_sizes};
    use std::io::{Read, Write};
    use std::os::fd::AsRawFd;

    struct MockBus {
        sock: UnixStream,
        buf: Vec<u8>,
        serial: u32,
    }

    impl MockBus {
        fn new(sock: UnixStream, expect_unix_fd: bool) -> Self {
            let mut bus = Self {
                sock,
                buf: Vec::new(),
                serial: 100,
            };
            let mut zero = [0u8; 1];
            bus.sock.read_exact(&mut zero).unwrap();
            assert!(bus.line().starts_with("AUTH EXTERNAL"));
            bus.sock.write_all(b"OK 0123456789abcdef\r\n").unwrap();
            if expect_unix_fd {
                assert_eq!(bus.line(), "NEGOTIATE_UNIX_FD");
                bus.sock.write_all(b"AGREE_UNIX_FD\r\n").unwrap();
            }
            assert_eq!(bus.line(), "BEGIN");
            let hello = bus.read();
            assert_eq!(hello.member.as_deref(), Some("Hello"));
            bus.reply(&hello, &[Value::String(":1.42".into())]);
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
                assert!(n > 0, "client hung up");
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
                assert!(n > 0, "client hung up");
                self.buf.extend_from_slice(&chunk[..n]);
            }
        }

        fn send(
            &mut self,
            kind: MsgType,
            path: Option<&str>,
            iface: Option<&str>,
            member: Option<&str>,
            error: Option<&str>,
            reply_to: Option<u32>,
            body: &[Value],
        ) -> u32 {
            self.serial += 1;
            let bytes = encode_message(
                kind,
                0,
                self.serial,
                path,
                iface,
                member,
                error,
                reply_to,
                Some(":1.42"),
                body,
                0,
            )
            .unwrap();
            self.sock.write_all(&bytes).unwrap();
            self.serial
        }

        fn reply(&mut self, to: &Message, body: &[Value]) {
            self.send(
                MsgType::MethodReturn,
                None,
                None,
                None,
                None,
                Some(to.serial),
                body,
            );
        }

        fn reply_with_fd(&mut self, to: &Message, fd: RawFd) {
            self.serial += 1;
            let payload = encode_message(
                MsgType::MethodReturn,
                1,
                self.serial,
                None,
                None,
                None,
                None,
                Some(to.serial),
                Some(":1.42"),
                &[Value::UnixFd(0)],
                1,
            )
            .unwrap();
            let mut iov = libc::iovec {
                iov_base: payload.as_ptr() as *mut _,
                iov_len: payload.len(),
            };
            let cmsg_len =
                unsafe { libc::CMSG_SPACE(std::mem::size_of::<RawFd>() as u32) } as usize;
            let mut cbuf = vec![0u8; cmsg_len];
            let mut hdr: libc::msghdr = unsafe { std::mem::zeroed() };
            hdr.msg_iov = &mut iov;
            hdr.msg_iovlen = 1;
            hdr.msg_control = cbuf.as_mut_ptr().cast();
            hdr.msg_controllen = cmsg_len as _;
            unsafe {
                let cm = libc::CMSG_FIRSTHDR(&hdr);
                (*cm).cmsg_level = libc::SOL_SOCKET;
                (*cm).cmsg_type = libc::SCM_RIGHTS;
                (*cm).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<RawFd>() as u32) as _;
                std::ptr::write_unaligned(libc::CMSG_DATA(cm).cast::<RawFd>(), fd);
                let sent = libc::sendmsg(self.sock.as_raw_fd(), &hdr, 0);
                assert_eq!(sent as usize, payload.len());
            }
        }
    }

    fn session_props(service: &str, remote: bool, state: &str) -> Value {
        Value::dict_bytes(vec![
            ("Service", Value::String(service.into())),
            ("Remote", Value::Bool(remote)),
            ("State", Value::String(state.into())),
        ])
    }

    fn list_sessions_val(entries: &[(&str, &str)]) -> Value {
        Value::Array(
            "(susso)".into(),
            entries
                .iter()
                .map(|(id, path)| {
                    Value::Struct(vec![
                        Value::String((*id).into()),
                        Value::Uint32(0),
                        Value::String("root".into()),
                        Value::String(String::new()),
                        Value::ObjectPath((*path).into()),
                    ])
                })
                .collect(),
        )
    }

    #[test]
    fn parses_block_inhibited_tokens() {
        assert_eq!(parse_block_inhibited(""), BlockInhibits::default());
        assert_eq!(
            parse_block_inhibited("sleep"),
            BlockInhibits { idle: false, sleep: true }
        );
        assert_eq!(
            parse_block_inhibited("idle"),
            BlockInhibits { idle: true, sleep: false }
        );
        assert_eq!(
            parse_block_inhibited("shutdown:sleep:idle:handle-power-key"),
            BlockInhibits { idle: true, sleep: true }
        );
        assert_eq!(
            parse_block_inhibited("handle-power-key:shutdown"),
            BlockInhibits::default()
        );
    }

    #[test]
    fn inhibit_watcher_tracks_properties_and_logind_restart() {
        let (client, server) = UnixStream::pair().unwrap();
        let (step_tx, step_rx) = std::sync::mpsc::channel::<()>();
        let bus_thread = std::thread::spawn(move || {
            let mut bus = MockBus::new(server, false);
            for _ in 0..2 {
                let m = bus.read();
                assert_eq!(m.member.as_deref(), Some("AddMatch"));
                bus.reply(&m, &[]);
            }
            let get = bus.read();
            assert_eq!(get.member.as_deref(), Some("Get"));
            assert_eq!(get.flags & NO_AUTO_START, NO_AUTO_START);
            bus.reply(&get, &[Value::Variant(Box::new(Value::String("sleep".into())))]);
            step_rx.recv().unwrap();

            // PropertiesChanged -> idle:sleep
            bus.send(
                MsgType::Signal,
                Some(LOGIND_PATH),
                Some(PROPERTIES_IFACE),
                Some("PropertiesChanged"),
                None,
                None,
                &[
                    Value::String(MANAGER_IFACE.into()),
                    Value::dict_bytes(vec![("BlockInhibited", Value::String("idle:sleep".into()))]),
                    Value::Array("s".into(), Vec::new()),
                ],
            );
            step_rx.recv().unwrap();

            // logind stops -> NameOwnerChanged with empty new owner -> fail-open
            bus.send(
                MsgType::Signal,
                Some("/org/freedesktop/DBus"),
                Some(DBUS_IFACE),
                Some("NameOwnerChanged"),
                None,
                None,
                &[
                    Value::String(LOGIND_SERVICE.into()),
                    Value::String(":1.1".into()),
                    Value::String(String::new()),
                ],
            );
            step_rx.recv().unwrap();

            // logind comes back -> watcher re-queries Get
            bus.send(
                MsgType::Signal,
                Some("/org/freedesktop/DBus"),
                Some(DBUS_IFACE),
                Some("NameOwnerChanged"),
                None,
                None,
                &[
                    Value::String(LOGIND_SERVICE.into()),
                    Value::String(String::new()),
                    Value::String(":1.2".into()),
                ],
            );
            let get2 = bus.read();
            assert_eq!(get2.member.as_deref(), Some("Get"));
            bus.reply(&get2, &[Value::Variant(Box::new(Value::String("idle".into())))]);
            step_rx.recv().unwrap();
            bus
        });

        let conn = Connection::from_stream(client, false).unwrap();
        let mut watcher = InhibitWatcher::with_connection(conn).unwrap();
        let next_state = |watcher: &mut InhibitWatcher| -> BlockInhibits {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                assert!(Instant::now() < deadline, "timed out waiting for BlockInhibits change");
                if watcher.conn.poll_readable(50).unwrap() {
                    if let Some(st) = watcher.read().unwrap() {
                        return st;
                    }
                }
            }
        };

        assert_eq!(next_state(&mut watcher), BlockInhibits { idle: false, sleep: true });
        step_tx.send(()).unwrap();
        assert_eq!(next_state(&mut watcher), BlockInhibits { idle: true, sleep: true });
        step_tx.send(()).unwrap();
        assert_eq!(next_state(&mut watcher), BlockInhibits { idle: false, sleep: false });
        step_tx.send(()).unwrap();
        assert_eq!(next_state(&mut watcher), BlockInhibits { idle: true, sleep: false });
        step_tx.send(()).unwrap();

        let bus = bus_thread.join().unwrap();
        drop(bus);
    }

    #[test]
    fn ssh_inhibitor_tracks_sessions_closing_state_races_and_lock_fd() {
        let (client, server) = UnixStream::pair().unwrap();
        let (lock_peer_keep, lock_peer_send) = UnixStream::pair().unwrap();
        let (lock2_keep, lock2_send) = UnixStream::pair().unwrap();
        let (lock3_keep, lock3_send) = UnixStream::pair().unwrap();
        let (step_tx, step_rx) = std::sync::mpsc::channel::<()>();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();

        let bus_thread = std::thread::spawn(move || {
            let mut bus = MockBus::new(server, true);
            for _ in 0..4 {
                let m = bus.read();
                assert_eq!(m.member.as_deref(), Some("AddMatch"));
                bus.reply(&m, &[]);
            }
            // Initial ListSessions: one non-ssh local session + one active sshd session.
            let list = bus.read();
            assert_eq!(list.member.as_deref(), Some("ListSessions"));
            bus.reply(
                &list,
                &[list_sessions_val(&[
                    ("1", "/org/freedesktop/login1/session/_31"),
                    ("2", "/org/freedesktop/login1/session/_32"),
                ])],
            );

            // Inspect both sessions.
            for _ in 0..2 {
                let get_all = bus.read();
                assert_eq!(get_all.member.as_deref(), Some("GetAll"));
                match get_all.path.as_deref() {
                    Some("/org/freedesktop/login1/session/_31") => {
                        bus.reply(&get_all, &[session_props("login", false, "active")]);
                    }
                    Some("/org/freedesktop/login1/session/_32") => {
                        bus.reply(&get_all, &[session_props("sshd", true, "active")]);
                    }
                    other => panic!("unexpected path: {other:?}"),
                }
            }

            // Client must acquire a sleep block inhibitor lock via SCM_RIGHTS.
            let inh = bus.read();
            assert_eq!(inh.member.as_deref(), Some("Inhibit"));
            assert_eq!(inh.body[0].as_str(), Some("sleep"));
            assert_eq!(inh.body[1].as_str(), Some("sshd"));
            assert_eq!(inh.body[3].as_str(), Some("block"));
            bus.reply_with_fd(&inh, lock_peer_send.as_raw_fd());
            drop(lock_peer_send);
            step_rx.recv().unwrap();

            // Session _32 moves to "closing" (e.g. nohup child lingers): lock fd must drop!
            bus.send(
                MsgType::Signal,
                Some("/org/freedesktop/login1/session/_32"),
                Some(PROPERTIES_IFACE),
                Some("PropertiesChanged"),
                None,
                None,
                &[
                    Value::String(SESSION_IFACE.into()),
                    Value::dict_bytes(vec![("State", Value::String("closing".into()))]),
                    Value::Array("s".into(), Vec::new()),
                ],
            );

            let mut peer = lock_peer_keep;
            peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut b = [0u8; 1];
            assert_eq!(
                peer.read(&mut b).unwrap(),
                0,
                "first inhibit lock fd must close on State=closing"
            );
            step_rx.recv().unwrap();

            // Race 1: SessionNew _33 followed immediately by SessionRemoved _33
            // BEFORE GetAll reply arrives. Must NOT acquire a lock.
            bus.send(
                MsgType::Signal,
                Some(LOGIND_PATH),
                Some(MANAGER_IFACE),
                Some("SessionNew"),
                None,
                None,
                &[
                    Value::String("3".into()),
                    Value::ObjectPath("/org/freedesktop/login1/session/_33".into()),
                ],
            );
            let get3 = bus.read();
            assert_eq!(get3.path.as_deref(), Some("/org/freedesktop/login1/session/_33"));
            bus.send(
                MsgType::Signal,
                Some(LOGIND_PATH),
                Some(MANAGER_IFACE),
                Some("SessionRemoved"),
                None,
                None,
                &[
                    Value::String("3".into()),
                    Value::ObjectPath("/org/freedesktop/login1/session/_33".into()),
                ],
            );
            bus.reply(&get3, &[session_props("sshd", true, "active")]);

            // Real SSH session _34 arrives in "online" state -> acquires second lock.
            bus.send(
                MsgType::Signal,
                Some(LOGIND_PATH),
                Some(MANAGER_IFACE),
                Some("SessionNew"),
                None,
                None,
                &[
                    Value::String("4".into()),
                    Value::ObjectPath("/org/freedesktop/login1/session/_34".into()),
                ],
            );
            let get4 = bus.read();
            assert_eq!(get4.path.as_deref(), Some("/org/freedesktop/login1/session/_34"));
            bus.reply(&get4, &[session_props("sshd", true, "online")]);

            let inh2 = bus.read();
            assert_eq!(inh2.member.as_deref(), Some("Inhibit"));
            bus.reply_with_fd(&inh2, lock2_send.as_raw_fd());
            drop(lock2_send);
            step_rx.recv().unwrap();

            // SessionRemoved _34 releases second lock.
            bus.send(
                MsgType::Signal,
                Some(LOGIND_PATH),
                Some(MANAGER_IFACE),
                Some("SessionRemoved"),
                None,
                None,
                &[
                    Value::String("4".into()),
                    Value::ObjectPath("/org/freedesktop/login1/session/_34".into()),
                ],
            );
            let mut peer2 = lock2_keep;
            peer2.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            assert_eq!(
                peer2.read(&mut b).unwrap(),
                0,
                "second inhibit lock fd must close on SessionRemoved"
            );
            step_rx.recv().unwrap();

            // Race 2: SessionRemoved _35 arrives WHILE Inhibit() is in flight.
            // The returned fd must be dropped immediately instead of leaked.
            bus.send(
                MsgType::Signal,
                Some(LOGIND_PATH),
                Some(MANAGER_IFACE),
                Some("SessionNew"),
                None,
                None,
                &[
                    Value::String("5".into()),
                    Value::ObjectPath("/org/freedesktop/login1/session/_35".into()),
                ],
            );
            let get5 = bus.read();
            bus.reply(&get5, &[session_props("sshd", true, "active")]);
            let inh3 = bus.read();
            assert_eq!(inh3.member.as_deref(), Some("Inhibit"));
            bus.send(
                MsgType::Signal,
                Some(LOGIND_PATH),
                Some(MANAGER_IFACE),
                Some("SessionRemoved"),
                None,
                None,
                &[
                    Value::String("5".into()),
                    Value::ObjectPath("/org/freedesktop/login1/session/_35".into()),
                ],
            );
            bus.reply_with_fd(&inh3, lock3_send.as_raw_fd());
            drop(lock3_send);
            let mut peer3 = lock3_keep;
            peer3.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            assert_eq!(
                peer3.read(&mut b).unwrap(),
                0,
                "in-flight Inhibit fd must drop immediately when session ends before reply"
            );
            done_tx.send(()).unwrap();
            step_rx.recv().unwrap();
            bus
        });

        let conn = Connection::from_stream(client, true).unwrap();
        let mut inhibitor = SshInhibitor::with_connection(conn).unwrap();
        let wait_for = |inhibitor: &mut SshInhibitor, cond: &dyn Fn(&SshInhibitor) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !cond(inhibitor) {
                assert!(Instant::now() < deadline, "timed out waiting for ssh inhibitor state");
                if inhibitor.conn.poll_readable(50).unwrap() {
                    inhibitor.read().unwrap();
                }
            }
        };

        wait_for(&mut inhibitor, &|i| i.has_lock() && i.active_sessions() == 1);
        step_tx.send(()).unwrap();

        wait_for(&mut inhibitor, &|i| !i.has_lock() && i.active_sessions() == 0);
        step_tx.send(()).unwrap();

        wait_for(&mut inhibitor, &|i| i.has_lock() && i.active_sessions() == 1);
        step_tx.send(()).unwrap();

        wait_for(&mut inhibitor, &|i| !i.has_lock() && i.active_sessions() == 0);
        step_tx.send(()).unwrap();

        // Pump Race 2 until the server confirms peer3 observed EOF on the dropped lock fd.
        let deadline = Instant::now() + Duration::from_secs(5);
        while done_rx.try_recv().is_err() {
            assert!(Instant::now() < deadline, "timed out waiting for Race 2 lock fd drop");
            if inhibitor.conn.poll_readable(20).unwrap() {
                inhibitor.read().unwrap();
            }
        }
        assert!(!inhibitor.has_lock());
        assert!(!inhibitor.inhibit_in_flight);
        assert_eq!(inhibitor.active_sessions(), 0);
        step_tx.send(()).unwrap();

        let bus = bus_thread.join().unwrap();
        drop(bus);
    }

    #[test]
    fn ssh_inhibitor_accepts_opening_state_and_detects_silent_closing_on_tick() {
        let (client, server) = UnixStream::pair().unwrap();
        let (lock_peer_keep, lock_peer_send) = UnixStream::pair().unwrap();
        let (step_tx, step_rx) = std::sync::mpsc::channel::<()>();

        let bus_thread = std::thread::spawn(move || {
            let mut bus = MockBus::new(server, true);
            for _ in 0..4 {
                let m = bus.read();
                assert_eq!(m.member.as_deref(), Some("AddMatch"));
                bus.reply(&m, &[]);
            }
            let list = bus.read();
            assert_eq!(list.member.as_deref(), Some("ListSessions"));
            bus.reply(&list, &[list_sessions_val(&[])]);

            // SessionNew arrives while session-N.scope is still starting (State == "opening"),
            // matching real systemd v257 behavior where no PropertiesChanged("State") follows.
            bus.send(
                MsgType::Signal,
                Some(LOGIND_PATH),
                Some(MANAGER_IFACE),
                Some("SessionNew"),
                None,
                None,
                &[
                    Value::String("9".into()),
                    Value::ObjectPath("/org/freedesktop/login1/session/_39".into()),
                ],
            );
            let get_all = bus.read();
            assert_eq!(get_all.member.as_deref(), Some("GetAll"));
            bus.reply(&get_all, &[session_props("sshd", true, "opening")]);

            let inh = bus.read();
            assert_eq!(inh.member.as_deref(), Some("Inhibit"));
            bus.reply_with_fd(&inh, lock_peer_send.as_raw_fd());
            drop(lock_peer_send);
            step_rx.recv().unwrap();

            // Client ticks after SESSION_REFRESH_EVERY and queries Properties.Get("State");
            // logind silently flipped State to "closing" (e.g. lingering nohup child).
            let get_state = bus.read();
            assert_eq!(get_state.member.as_deref(), Some("Get"));
            assert_eq!(get_state.path.as_deref(), Some("/org/freedesktop/login1/session/_39"));
            assert_eq!(get_state.body[1].as_str(), Some("State"));
            bus.reply(
                &get_state,
                &[Value::Variant(Box::new(Value::String("closing".into())))],
            );

            let mut peer = lock_peer_keep;
            peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut b = [0u8; 1];
            assert_eq!(
                peer.read(&mut b).unwrap(),
                0,
                "inhibit lock fd must close after periodic State refresh observes closing"
            );
            step_rx.recv().unwrap();
            bus
        });

        let conn = Connection::from_stream(client, true).unwrap();
        let mut inhibitor = SshInhibitor::with_connection(conn).unwrap();
        let wait_for = |inhibitor: &mut SshInhibitor, cond: &dyn Fn(&SshInhibitor) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !cond(inhibitor) {
                assert!(Instant::now() < deadline, "timed out waiting for ssh inhibitor state");
                if inhibitor.conn.poll_readable(50).unwrap() {
                    inhibitor.read().unwrap();
                }
            }
        };

        wait_for(&mut inhibitor, &|i| i.has_lock() && i.active_sessions() == 1);
        step_tx.send(()).unwrap();

        // Advance past SESSION_REFRESH_EVERY so tick() refreshes State.
        inhibitor
            .tick(Instant::now() + SESSION_REFRESH_EVERY + Duration::from_secs(1))
            .unwrap();
        wait_for(&mut inhibitor, &|i| !i.has_lock() && i.active_sessions() == 0);
        step_tx.send(()).unwrap();

        let bus = bus_thread.join().unwrap();
        drop(bus);
    }
}
