//! Gizlet unified virtual gamepad daemon (`gizlet-inputd`) and Launcher IPC client.
//!
//! Normalizes all physical handheld controllers (RK3326, H700, RK3566, A133P,
//! RG351V, RG351MP) and external Bluetooth / USB gamepads into canonical Xbox 360
//! virtual gamepads (`gizlet-vpad/slot0..3`) exposed via `/dev/uinput`.

pub mod app_input;
pub mod config;
#[cfg(target_os = "linux")]
pub mod daemon;
pub mod fn_tap;
pub mod normalize;
pub mod uinput;
pub mod virtual_fn;

pub use app_input::{
    AppInputConfig, AppInputProfile, ButtonBinding, ForegroundOverrideTracker, GameButton,
    OverrideSuspendMode,
};
pub use config::{DeviceProfile, ExtAction, ExtraBindings, InputdConfig, SlotMode};
pub use fn_tap::{FnTapFilter, FnTapOutput};
pub use normalize::{CanonicalState, PhysicalDeviceInfo, RawPhysicalEvent, Transport};
pub use uinput::{VPAD_BUS, VPAD_NAME, VPAD_PHYS_PREFIX, VPAD_PRODUCT, VPAD_VENDOR, VPAD_VERSION};
pub use virtual_fn::{SelectHoldFilter, SelectPreSync};

use serde::{Deserialize, Serialize};
#[cfg(unix)]
use std::io::{BufRead, BufReader, Write};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
#[cfg(target_os = "linux")]
use std::process::{Command, Stdio};
use std::sync::mpsc;
#[cfg(unix)]
use std::thread;
#[cfg(unix)]
use std::time::{Duration, Instant};

pub const UNIT: &str = "gizlet-inputd.service";
pub const SOCKET_PATH: &str = "/run/gizlet/inputd.sock";
pub const RUNTIME_UDEV_RULE_PATH: &str = "/run/udev/rules.d/85-gizlet-inputd.rules";

/// Snapshot pushed by `gizlet-inputd` to connected Launcher / SysUI / CLI clients.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct InputdSnapshot {
    pub config: InputdConfig,
    pub devices: Vec<PhysicalDeviceInfo>,
    pub builtin_stickless: bool,
    pub has_extra_controls: bool,
    pub fn_switch_state: Option<bool>,
    pub active_slots: Vec<u8>,
    #[serde(default)]
    pub app_input: AppInputConfig,
    #[serde(default)]
    pub foreground_app: Option<String>,
    #[serde(default)]
    pub suspend_mode: OverrideSuspendMode,
}

impl InputdSnapshot {
    /// Whether any connected device exposes an extended F1 key (`BTN_TRIGGER_HAPPY1`).
    pub fn has_f1(&self) -> bool {
        self.devices.iter().any(|d| d.connected && d.has_f1)
    }

    /// Whether any connected device exposes an extended F2 key (`BTN_TRIGGER_HAPPY2`).
    pub fn has_f2(&self) -> bool {
        self.devices.iter().any(|d| d.connected && d.has_f2)
    }

    /// Whether any connected device exposes a physical FN slide switch (`SW_KEYPAD_SLIDE`).
    pub fn has_fn_switch(&self) -> bool {
        self.devices.iter().any(|d| d.connected && d.has_fn_switch)
    }
}

/// Compact Bluetooth TV remote button snapshot injected by `gizlet-bt-remote`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteGamepadInput {
    pub south: bool,
    pub east: bool,
    pub north: bool,
    pub west: bool,
    pub l1: bool,
    pub r1: bool,
    pub l2: bool,
    pub r2: bool,
    pub select: bool,
    pub start: bool,
    pub mode: bool,
    pub l3: bool,
    pub r3: bool,
    pub hat_x: i8,
    pub hat_y: i8,
}

impl RemoteGamepadInput {
    pub fn into_canonical(self) -> CanonicalState {
        CanonicalState {
            south: self.south,
            east: self.east,
            north: self.north,
            west: self.west,
            l1: self.l1,
            r1: self.r1,
            select: self.select,
            start: self.start,
            mode: self.mode,
            l3: self.l3,
            r3: self.r3,
            hat_x: self.hat_x.clamp(-1, 1),
            hat_y: self.hat_y.clamp(-1, 1),
            lx: 0,
            ly: 0,
            rx: 0,
            ry: 0,
            lt: if self.l2 { 255 } else { 0 },
            rt: if self.r2 { 255 } else { 0 },
        }
    }
}

/// JSON-lines commands sent to `/run/gizlet/inputd.sock`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum InputdCommand {
    GetState,
    Reload,
    UpdateDevice { profile: DeviceProfile },
    ResetDevice { id: String },
    SetDpadAsLeftStick { enabled: bool },
    SetRumbleEnabled { enabled: bool },
    SetExtraBindings { bindings: ExtraBindings },
    SubscribeRaw { active: bool },
    InjectRemote { state: Option<RemoteGamepadInput> },
    SetProfileDefaultInput { profile: AppInputProfile },
    SetAppInputProfile { app_id: String, profile: AppInputProfile },
    ResetAppInputProfile { app_id: String },
    SetForegroundApp { app_id: Option<String> },
    SetSuspendAppOverride { mode: OverrideSuspendMode },
}

/// JSON-lines events sent from `gizlet-inputd` to subscribed clients.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum InputdEvent {
    State(InputdSnapshot),
    Raw(RawPhysicalEvent),
}

/// Whether a physical path string (`EVIOCGPHYS`) belongs to a `gizlet-inputd`
/// canonical virtual gamepad (`gizlet-vpad/*`).
pub fn is_vpad_phys(phys: &str) -> bool {
    phys.starts_with(VPAD_PHYS_PREFIX)
}

/// Checks via `EVIOCGPHYS` whether an open evdev fd is a `gizlet-inputd` virtual gamepad.
#[cfg(target_os = "linux")]
pub fn is_vpad_fd(fd: libc::c_int) -> bool {
    const EVIOCGPHYS_128: libc::c_ulong = (2 << 30) | (128 << 16) | ((b'E' as libc::c_ulong) << 8) | 0x07;
    let mut buf = [0u8; 128];
    if unsafe { libc::ioctl(fd, EVIOCGPHYS_128 as _, buf.as_mut_ptr()) } < 0 {
        return false;
    }
    let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    std::str::from_utf8(&buf[..len]).is_ok_and(is_vpad_phys)
}

#[cfg(not(target_os = "linux"))]
pub fn is_vpad_fd(_fd: i32) -> bool {
    false
}

/// Returns true if at least one `gizlet-vpad/*` virtual gamepad is currently registered
/// in sysfs (`/sys/class/input/event*/device/phys`).
#[cfg(target_os = "linux")]
pub fn has_active_vpad() -> bool {
    let Ok(entries) = std::fs::read_dir("/sys/class/input") else {
        return false;
    };
    for entry in entries.flatten() {
        if !entry.file_name().to_string_lossy().starts_with("event") {
            continue;
        }
        if let Ok(phys) = std::fs::read_to_string(entry.path().join("device/phys")) {
            if is_vpad_phys(phys.trim()) {
                return true;
            }
        }
    }
    false
}

#[cfg(not(target_os = "linux"))]
pub fn has_active_vpad() -> bool {
    false
}

/// Returns true when `gizlet-inputd` is live and managing virtual gamepads
/// (used to avoid double-applying A/B swaps in Launcher, FN menu, confirm bar,
/// and `GIZLET_SWAP_AB` app launches).
#[cfg(target_os = "linux")]
pub fn is_active() -> bool {
    Path::new(SOCKET_PATH).exists() && has_active_vpad()
}

#[cfg(not(target_os = "linux"))]
pub fn is_active() -> bool {
    false
}

/// Helper for root system consumers (`sysui`, `confirm`, `supervise`):
/// when `gizlet-inputd` has an active virtual gamepad (`gizlet-vpad/*`), skip raw
/// physical gamepad nodes so root processes do not contend with `inputd`'s `EVIOCGRAB`
/// or double-count buttons. Automatically falls back to physical nodes if `inputd` is off.
#[cfg(target_os = "linux")]
pub fn should_skip_physical_gamepad(fd: libc::c_int) -> bool {
    !is_vpad_fd(fd) && has_active_vpad()
}

#[cfg(not(target_os = "linux"))]
pub fn should_skip_physical_gamepad(_fd: i32) -> bool {
    false
}

/// One-shot synchronous IPC query to `gizlet-inputd` (used by `sysui`, CLI, `bt-remote`).
#[cfg(unix)]
pub fn query_snapshot() -> Option<InputdSnapshot> {
    let mut stream = UnixStream::connect(SOCKET_PATH).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(250)));
    let line = serde_json::to_string(&InputdCommand::GetState).ok()?;
    stream.write_all(line.as_bytes()).ok()?;
    stream.write_all(b"\n").ok()?;
    let mut reader = BufReader::new(stream);
    let mut buf = String::new();
    let n = reader.read_line(&mut buf).ok()?;
    if n == 0 {
        return None;
    }
    match serde_json::from_str::<InputdEvent>(buf.trim()).ok()? {
        InputdEvent::State(snap) => Some(snap),
        InputdEvent::Raw(_) => None,
    }
}

#[cfg(not(unix))]
pub fn query_snapshot() -> Option<InputdSnapshot> {
    None
}

/// One-shot fire-and-forget command to `gizlet-inputd` (e.g. from `sysui` FN menu or `bt-remote`).
#[cfg(unix)]
pub fn send_command_oneshot(cmd: &InputdCommand) -> bool {
    let Ok(mut stream) = UnixStream::connect(SOCKET_PATH) else {
        return false;
    };
    let _ = stream.set_write_timeout(Some(Duration::from_millis(200)));
    let Ok(line) = serde_json::to_string(cmd) else {
        return false;
    };
    stream.write_all(line.as_bytes()).is_ok() && stream.write_all(b"\n").is_ok()
}

#[cfg(not(unix))]
pub fn send_command_oneshot(_cmd: &InputdCommand) -> bool {
    false
}

/// Connection-scoped RAII lease declaring that `app_id` is the active foreground
/// application. `gizlet-inputd` automatically revokes the lease on socket EOF if
/// the supervisor exits or crashes (`SIGKILL`).
pub struct InputdForegroundLease {
    #[cfg(unix)]
    socket_path: PathBuf,
    #[cfg(unix)]
    app_id: String,
    #[cfg(unix)]
    stream: Option<UnixStream>,
    #[cfg(unix)]
    last_retry: Instant,
}

impl InputdForegroundLease {
    pub fn acquire(app_id: &str) -> Self {
        Self::acquire_at(Path::new(SOCKET_PATH), app_id)
    }

    pub fn acquire_at(socket_path: &Path, app_id: &str) -> Self {
        #[cfg(unix)]
        {
            let mut lease = Self {
                socket_path: socket_path.to_path_buf(),
                app_id: app_id.to_string(),
                stream: None,
                last_retry: Instant::now() - Duration::from_secs(1),
            };
            lease.try_connect();
            lease
        }
        #[cfg(not(unix))]
        {
            let _ = (socket_path, app_id);
            Self {}
        }
    }

    /// Re-establishes the lease (throttled to every 500 ms) if `gizlet-inputd`
    /// restarted while the supervised app remained in the foreground.
    pub fn poll_reconnect(&mut self) {
        #[cfg(unix)]
        {
            if let Some(stream) = self.stream.as_ref() {
                if !socket_is_alive(stream) {
                    self.stream = None;
                }
            }
            if self.stream.is_none() && self.last_retry.elapsed() >= Duration::from_millis(500) {
                self.try_connect();
            }
        }
    }

    #[cfg(unix)]
    fn try_connect(&mut self) {
        self.last_retry = Instant::now();
        let Ok(mut stream) = UnixStream::connect(&self.socket_path) else {
            return;
        };
        let _ = stream.set_write_timeout(Some(Duration::from_millis(200)));
        let cmd = InputdCommand::SetForegroundApp {
            app_id: Some(self.app_id.clone()),
        };
        if send_line(&mut stream, &cmd).is_ok() {
            self.stream = Some(stream);
        }
    }
}

impl Drop for InputdForegroundLease {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(mut stream) = self.stream.take() {
            let _ = send_line(&mut stream, &InputdCommand::SetForegroundApp { app_id: None });
        }
    }
}

/// Connection-scoped RAII lease suspending Layer 2 overrides (`AppOnly` for FN
/// menu / launch splash / OSD confirm bar, or `All` while recording keys on
/// `Page::AppButtonMap`). Both `acquire` and `Drop` wait for a synchronous
/// `InputdEvent::State` ACK so `gizlet-inputd` finishes reconciling vpads before
/// the caller drains or ungrabs evdev devices.
pub struct InputdSuspendLease {
    #[cfg(unix)]
    stream: Option<UnixStream>,
}

impl InputdSuspendLease {
    pub fn acquire(mode: OverrideSuspendMode) -> Self {
        Self::acquire_at(Path::new(SOCKET_PATH), mode)
    }

    pub fn acquire_at(socket_path: &Path, mode: OverrideSuspendMode) -> Self {
        #[cfg(unix)]
        {
            if mode == OverrideSuspendMode::None {
                return Self { stream: None };
            }
            let Ok(mut stream) = UnixStream::connect(socket_path) else {
                return Self { stream: None };
            };
            let _ = stream.set_write_timeout(Some(Duration::from_millis(250)));
            let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
            if send_line(&mut stream, &InputdCommand::SetSuspendAppOverride { mode }).is_err() {
                return Self { stream: None };
            }
            let _ = wait_for_state_ack(&stream);
            Self { stream: Some(stream) }
        }
        #[cfg(not(unix))]
        {
            let _ = (socket_path, mode);
            Self {}
        }
    }
}

impl Drop for InputdSuspendLease {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(mut stream) = self.stream.take() {
            let _ = stream.set_write_timeout(Some(Duration::from_millis(150)));
            let _ = stream.set_read_timeout(Some(Duration::from_millis(150)));
            if send_line(
                &mut stream,
                &InputdCommand::SetSuspendAppOverride {
                    mode: OverrideSuspendMode::None,
                },
            )
            .is_ok()
            {
                let _ = wait_for_state_ack(&stream);
            }
        }
    }
}

#[cfg(unix)]
fn wait_for_state_ack(stream: &UnixStream) -> bool {
    let Ok(cloned) = stream.try_clone() else {
        return false;
    };
    let mut reader = BufReader::new(cloned);
    let mut buf = String::new();
    match reader.read_line(&mut buf) {
        Ok(n) if n > 0 => matches!(
            serde_json::from_str::<InputdEvent>(buf.trim()),
            Ok(InputdEvent::State(_))
        ),
        _ => false,
    }
}

#[cfg(unix)]
fn socket_is_alive(stream: &UnixStream) -> bool {
    use std::os::fd::AsRawFd;
    let mut pfd = libc::pollfd {
        fd: stream.as_raw_fd(),
        events: libc::POLLIN | libc::POLLHUP | libc::POLLERR,
        revents: 0,
    };
    let rc = unsafe { libc::poll(&mut pfd, 1, 0) };
    if rc <= 0 {
        return true;
    }
    if (pfd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)) != 0 {
        return false;
    }
    if (pfd.revents & libc::POLLIN) != 0 {
        let mut b = [0u8; 1];
        let n = unsafe {
            libc::recv(
                stream.as_raw_fd(),
                b.as_mut_ptr().cast(),
                1,
                libc::MSG_PEEK | libc::MSG_DONTWAIT,
            )
        };
        return n != 0;
    }
    true
}

/// Ensures `gizlet-inputd.service` is running under systemd (using the baked
/// unit on newer card images, or a transient `systemd-run` unit on OTA-upgraded
/// cards), waiting briefly for `/run/gizlet/inputd.sock` to become reachable.
pub fn ensure_running(prefix: &Path) -> Result<(), String> {
    #[cfg(not(target_os = "linux"))]
    {
        let _ = prefix;
        Ok(())
    }
    #[cfg(target_os = "linux")]
    {
        ensure_running_linux(prefix)
    }
}

#[cfg(target_os = "linux")]
fn ensure_running_linux(prefix: &Path) -> Result<(), String> {
    if !Path::new("/run/systemd/system").is_dir() || !Path::new("/dev/uinput").exists() {
        return Ok(());
    }
    let mut active_cmd = Command::new("systemctl");
    active_cmd.args(["is-active", "--quiet", UNIT]);
    let active = gizlet_base::process::isolate_child(&mut active_cmd)
        .status()
        .is_ok_and(|s| s.success());
    if active {
        return Ok(());
    }
    let mut reset_cmd = Command::new("systemctl");
    reset_cmd.args(["reset-failed", UNIT]).stderr(Stdio::null());
    let _ = gizlet_base::process::isolate_child(&mut reset_cmd).status();

    let mut started = false;
    if Path::new("/usr/lib/systemd/system/gizlet-inputd.service").is_file() {
        let mut start_cmd = Command::new("systemctl");
        start_cmd.args(["start", UNIT]);
        let _ = gizlet_base::process::isolate_child(&mut start_cmd).status();
        let mut check_cmd = Command::new("systemctl");
        check_cmd.args(["is-active", "--quiet", UNIT]);
        if gizlet_base::process::isolate_child(&mut check_cmd)
            .status()
            .is_ok_and(|s| s.success())
        {
            started = true;
        }
    }

    if !started {
        let release_runner = Path::new("/usr/lib/gizlet/launcher-release");
        let mut run_cmd = Command::new("systemd-run");
        run_cmd.args([
            &format!("--unit={UNIT}"),
            "--description=Gizlet unified virtual gamepad input daemon",
            "--property=Type=simple",
            "--property=OOMScoreAdjust=-500",
            "--property=Restart=always",
            "--property=RestartSec=200ms",
            "--collect",
            "--",
        ]);
        if release_runner.is_file() {
            run_cmd.arg(release_runner).args(["start", "--inputd"]);
        } else {
            let cli = gizlet_base::units::cli_path()?;
            let cli = gizlet_base::units::safe_path(&cli)
                .ok_or_else(|| format!("{} cannot be passed to systemd", cli.display()))?;
            run_cmd.arg(cli).args(["inputd", "serve"]);
        }
        let _ = prefix;
        let out = gizlet_base::process::isolate_child(&mut run_cmd)
            .output()
            .map_err(|e| format!("cannot run systemd-run: {e}"))?;
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
        }
    }

    let deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < deadline {
        if Path::new(SOCKET_PATH).exists() {
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }
    Ok(())
}

/// Persistent Launcher-side client connected to `/run/gizlet/inputd.sock`.
/// Gracefully reconnects in the background when the daemon starts or restarts.
pub struct InputdClient {
    cmd_tx: mpsc::Sender<InputdCommand>,
    event_rx: mpsc::Receiver<InputdEvent>,
}

impl InputdClient {
    pub fn connect_background() -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel::<InputdCommand>();
        let (event_tx, event_rx) = mpsc::channel::<InputdEvent>();
        #[cfg(unix)]
        {
            thread::Builder::new()
                .name("gizlet-inputd-ipc".into())
                .spawn(move || run_ipc_client(SOCKET_PATH, cmd_rx, event_tx))
                .ok();
        }
        #[cfg(not(unix))]
        let _ = (cmd_rx, event_tx);
        Self { cmd_tx, event_rx }
    }

    #[doc(hidden)]
    pub fn loopback_for_test() -> (Self, mpsc::Receiver<InputdCommand>, mpsc::Sender<InputdEvent>) {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (event_tx, event_rx) = mpsc::channel();
        (Self { cmd_tx, event_rx }, cmd_rx, event_tx)
    }

    pub fn send(&self, cmd: InputdCommand) {
        let _ = self.cmd_tx.send(cmd);
    }

    pub fn drain(&self) -> Vec<InputdEvent> {
        let mut out = Vec::new();
        while let Ok(ev) = self.event_rx.try_recv() {
            out.push(ev);
        }
        out
    }
}

#[cfg(unix)]
fn run_ipc_client(
    socket_path: &str,
    cmd_rx: mpsc::Receiver<InputdCommand>,
    event_tx: mpsc::Sender<InputdEvent>,
) {
    let mut pending: Vec<InputdCommand> = Vec::new();
    let mut disconnected = false;
    while !disconnected {
        match UnixStream::connect(socket_path) {
            Ok(mut stream) => {
                let _ = stream.set_read_timeout(Some(Duration::from_millis(120)));
                let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
                let Ok(read_stream) = stream.try_clone() else {
                    thread::sleep(Duration::from_millis(400));
                    continue;
                };
                let mut reader = BufReader::new(read_stream);
                let mut line = String::new();
                // Always request fresh state upon (re)connect.
                if send_line(&mut stream, &InputdCommand::GetState).is_err() {
                    thread::sleep(Duration::from_millis(300));
                    continue;
                }
                for cmd in pending.drain(..) {
                    let _ = send_line(&mut stream, &cmd);
                }
                loop {
                    loop {
                        match cmd_rx.try_recv() {
                            Ok(cmd) => {
                                if send_line(&mut stream, &cmd).is_err() {
                                    pending.push(cmd);
                                    break;
                                }
                            }
                            Err(mpsc::TryRecvError::Empty) => break,
                            Err(mpsc::TryRecvError::Disconnected) => {
                                disconnected = true;
                                break;
                            }
                        }
                    }
                    if disconnected || !pending.is_empty() {
                        break;
                    }
                    line.clear();
                    match reader.read_line(&mut line) {
                        Ok(0) => break,
                        Ok(_) => {
                            if let Ok(ev) = serde_json::from_str::<InputdEvent>(line.trim()) {
                                if event_tx.send(ev).is_err() {
                                    disconnected = true;
                                    break;
                                }
                            }
                        }
                        Err(e)
                            if matches!(
                                e.kind(),
                                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                            ) => {}
                        Err(_) => break,
                    }
                }
            }
            Err(_) => {
                // Drain queued commands while daemon is offline; keep only the last few.
                while let Ok(cmd) = cmd_rx.try_recv() {
                    pending.push(cmd);
                    if pending.len() > 8 {
                        pending.remove(0);
                    }
                }
                match cmd_rx.recv_timeout(Duration::from_millis(500)) {
                    Ok(cmd) => pending.push(cmd),
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        }
    }
}

#[cfg(unix)]
fn send_line(stream: &mut UnixStream, cmd: &InputdCommand) -> std::io::Result<()> {
    let encoded = serde_json::to_string(cmd)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    stream.write_all(encoded.as_bytes())?;
    stream.write_all(b"\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vpad_phys_prefix_detection() {
        assert!(is_vpad_phys("gizlet-vpad/slot0"));
        assert!(is_vpad_phys("gizlet-vpad/slot3"));
        assert!(!is_vpad_phys("gizlet-uinput-broker"));
        assert!(!is_vpad_phys("rocknix-singleadc-joypad/input0"));
    }

    #[test]
    fn remote_gamepad_input_converts_to_canonical_state() {
        let r = RemoteGamepadInput {
            east: true,
            l2: true,
            mode: true,
            hat_x: -5,
            hat_y: 2,
            ..RemoteGamepadInput::default()
        };
        let c = r.into_canonical();
        assert!(c.east && c.mode);
        assert_eq!(c.lt, 255);
        assert_eq!(c.rt, 0);
        assert_eq!(c.hat_x, -1);
        assert_eq!(c.hat_y, 1);
    }

    #[test]
    fn ipc_command_and_event_json_roundtrip() {
        let cmd = InputdCommand::SetDpadAsLeftStick { enabled: true };
        let j = serde_json::to_string(&cmd).unwrap();
        assert_eq!(serde_json::from_str::<InputdCommand>(&j).unwrap(), cmd);

        let snap = InputdSnapshot {
            builtin_stickless: true,
            active_slots: vec![0],
            ..InputdSnapshot::default()
        };
        let ev = InputdEvent::State(snap.clone());
        let ej = serde_json::to_string(&ev).unwrap();
        assert_eq!(serde_json::from_str::<InputdEvent>(&ej).unwrap(), ev);

        let fg = InputdCommand::SetForegroundApp {
            app_id: Some("io.gizlet.easyj2me".into()),
        };
        assert_eq!(
            serde_json::from_str::<InputdCommand>(&serde_json::to_string(&fg).unwrap()).unwrap(),
            fg
        );
        let sus = InputdCommand::SetSuspendAppOverride {
            mode: OverrideSuspendMode::AppOnly,
        };
        assert_eq!(
            serde_json::from_str::<InputdCommand>(&serde_json::to_string(&sus).unwrap()).unwrap(),
            sus
        );

        // Legacy PhysicalDeviceInfo snapshots without `has_mode` deserialize cleanly as false.
        let legacy_json = r#"{
            "id":"builtin","name":"RG351MP","transport":"builtin",
            "bustype":25,"vendor":1,"product":4488,"version":256,
            "has_sticks":true,"has_right_stick":true,"has_dpad":true,"has_rumble":false,
            "has_f1":false,"has_f2":false,"has_fn_switch":false,"connected":true
        }"#;
        let legacy: PhysicalDeviceInfo = serde_json::from_str(legacy_json).unwrap();
        assert!(!legacy.has_mode);
        let mut with_mode = legacy;
        with_mode.has_mode = true;
        let roundtrip: PhysicalDeviceInfo =
            serde_json::from_str(&serde_json::to_string(&with_mode).unwrap()).unwrap();
        assert!(roundtrip.has_mode);
    }

    #[test]
    fn snapshot_extra_control_queries_follow_connected_device_capabilities() {
        let mut dev = PhysicalDeviceInfo {
            id: "builtin".into(),
            name: "RGB10Max2".into(),
            transport: Transport::Builtin,
            bustype: 25,
            vendor: 1,
            product: 4488,
            version: 256,
            has_sticks: true,
            has_right_stick: true,
            has_dpad: true,
            has_rumble: false,
            has_mode: true,
            has_f1: true,
            has_f2: false,
            has_fn_switch: false,
            connected: true,
        };
        let snap = InputdSnapshot {
            devices: vec![dev.clone()],
            ..InputdSnapshot::default()
        };
        assert!(snap.has_f1());
        assert!(!snap.has_f2());
        assert!(!snap.has_fn_switch());

        // Disconnected devices must not expose extra controls.
        dev.connected = false;
        dev.has_f2 = true;
        dev.has_fn_switch = true;
        let disconnected = InputdSnapshot {
            devices: vec![dev],
            ..InputdSnapshot::default()
        };
        assert!(!disconnected.has_f1());
        assert!(!disconnected.has_f2());
        assert!(!disconnected.has_fn_switch());
    }

    #[cfg(unix)]
    #[test]
    fn suspend_and_foreground_leases_handshake_and_clean_up_over_unix_socket() {
        use std::os::unix::net::UnixListener;
        let sock = std::env::temp_dir().join(format!("gizlet-inputd-lease-test-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&sock);
        let listener = UnixListener::bind(&sock).unwrap();

        let server = thread::spawn(move || {
            let mut seen = Vec::new();
            // Connection 1: Suspend lease (acquire + drop -> 2 commands, 2 ACKs).
            let (mut s1, _) = listener.accept().unwrap();
            let mut r1 = BufReader::new(s1.try_clone().unwrap());
            for _ in 0..2 {
                let mut line = String::new();
                assert!(r1.read_line(&mut line).unwrap() > 0);
                let cmd: InputdCommand = serde_json::from_str(line.trim()).unwrap();
                seen.push(cmd);
                let ack = serde_json::to_string(&InputdEvent::State(InputdSnapshot::default())).unwrap();
                s1.write_all(format!("{ack}\n").as_bytes()).unwrap();
            }

            // Connection 2: Foreground lease (acquire + drop -> 2 commands).
            let (s2, _) = listener.accept().unwrap();
            let mut r2 = BufReader::new(s2);
            for _ in 0..2 {
                let mut line = String::new();
                assert!(r2.read_line(&mut line).unwrap() > 0);
                let cmd: InputdCommand = serde_json::from_str(line.trim()).unwrap();
                seen.push(cmd);
            }
            seen
        });

        {
            let _sus = InputdSuspendLease::acquire_at(&sock, OverrideSuspendMode::AppOnly);
        }
        {
            let _fg = InputdForegroundLease::acquire_at(&sock, "io.gizlet.easyj2me");
        }

        let seen = server.join().unwrap();
        let _ = std::fs::remove_file(&sock);
        assert_eq!(
            seen,
            vec![
                InputdCommand::SetSuspendAppOverride { mode: OverrideSuspendMode::AppOnly },
                InputdCommand::SetSuspendAppOverride { mode: OverrideSuspendMode::None },
                InputdCommand::SetForegroundApp { app_id: Some("io.gizlet.easyj2me".into()) },
                InputdCommand::SetForegroundApp { app_id: None },
            ]
        );
    }
}
