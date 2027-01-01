//! Gizlet unified virtual gamepad daemon (`gizlet-inputd`) and Launcher IPC client.
//!
//! Normalizes all physical handheld controllers (RK3326, H700, RK3566, A133P,
//! RG351V, RG351MP) and external Bluetooth / USB gamepads into canonical Xbox 360
//! virtual gamepads (`gizlet-vpad/slot0..3`) exposed via `/dev/uinput`.

pub mod config;
#[cfg(target_os = "linux")]
pub mod daemon;
pub mod fn_tap;
pub mod normalize;
pub mod uinput;
pub mod virtual_fn;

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
use std::path::Path;
#[cfg(target_os = "linux")]
use std::process::{Command, Stdio};
use std::sync::mpsc;
#[cfg(unix)]
use std::thread;
#[cfg(unix)]
use std::time::Duration;
#[cfg(target_os = "linux")]
use std::time::Instant;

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
    }
}
