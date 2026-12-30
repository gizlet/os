//! Standard pure-BLE TV remote virtual gamepad bridge (`gizlet-bt-remote`), ATVV
//! wireless microphone, AI voice dictation, and Launcher IPC client.

pub mod adpcm;
#[cfg(unix)]
pub mod atvv;
pub mod config;
#[cfg(unix)]
pub mod daemon;
pub mod dictation;
pub mod keymap;
#[cfg(unix)]
pub mod pw_mic;
#[cfg(unix)]
pub mod uhid;

use serde::{Deserialize, Serialize};
#[cfg(unix)]
use std::io::{BufRead, BufReader, Write};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::path::Path;
#[cfg(unix)]
use std::process::{Command, Stdio};
use std::sync::mpsc;
#[cfg(unix)]
use std::thread;
#[cfg(unix)]
use std::time::Duration;

pub const UNIT: &str = "gizlet-bt-remote.service";
pub const SOCKET_PATH: &str = "/run/gizlet/bt-remote.sock";
pub const VOLUME_CMD_SOCKET_NAME: &[u8] = b"gizlet-volume-cmd";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum DaemonCommand {
    Reload,
    SetSwapAb {
        swap_ab: bool,
    },
    SetTextMode {
        active: bool,
        #[serde(default)]
        session_id: u64,
    },
    CaptureStart {
        mac: String,
    },
    CaptureStop,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum DaemonEvent {
    Key {
        mac: String,
        code: u16,
        name: String,
        scan: Option<String>,
    },
    VoiceState {
        state: String,
        level: f32,
    },
    Dictation {
        text: String,
        #[serde(default)]
        session_id: Option<u64>,
    },
    DictationError {
        code: String,
        message: String,
        #[serde(default)]
        session_id: Option<u64>,
    },
}

/// Ensures `gizlet-bt-remote.service` is running under systemd (using the baked
/// unit on newer card images, or a transient `systemd-run` unit on older OTA cards).
pub fn ensure_running(prefix: &Path) -> Result<(), String> {
    #[cfg(not(unix))]
    {
        let _ = prefix;
        Ok(())
    }
    #[cfg(unix)]
    {
        ensure_running_unix(prefix)
    }
}

#[cfg(unix)]
fn ensure_running_unix(prefix: &Path) -> Result<(), String> {
    if !Path::new("/run/systemd/system").is_dir() || !gizlet_device::bluetooth::has_adapter() {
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

    if Path::new("/usr/lib/systemd/system/gizlet-bt-remote.service").is_file() {
        let mut start_cmd = Command::new("systemctl");
        start_cmd.args(["start", UNIT]);
        let _ = gizlet_base::process::isolate_child(&mut start_cmd).status();
        let mut check_cmd = Command::new("systemctl");
        check_cmd.args(["is-active", "--quiet", UNIT]);
        if gizlet_base::process::isolate_child(&mut check_cmd)
            .status()
            .is_ok_and(|s| s.success())
        {
            return Ok(());
        }
    }

    let cli = gizlet_base::units::cli_path()?;
    let cli = gizlet_base::units::safe_path(&cli)
        .ok_or_else(|| format!("{} cannot be passed to systemd", cli.display()))?;
    let _ = prefix;
    let mut run_cmd = Command::new("systemd-run");
    run_cmd.args([
        &format!("--unit={UNIT}"),
        "--description=Gizlet Bluetooth remote virtual gamepad and ATVV voice bridge",
        "--property=Type=simple",
        "--property=Restart=on-failure",
        "--property=RestartSec=2",
        "--collect",
        "--",
        cli,
        "bt-remote",
        "serve",
    ]);
    let out = gizlet_base::process::isolate_child(&mut run_cmd)
        .output()
        .map_err(|e| format!("cannot run systemd-run: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// Persistent Launcher-side client connected to `/run/gizlet/bt-remote.sock`.
/// Gracefully reconnects in the background when the daemon starts or restarts.
pub struct BtRemoteClient {
    cmd_tx: mpsc::Sender<DaemonCommand>,
    event_rx: mpsc::Receiver<DaemonEvent>,
}

impl BtRemoteClient {
    pub fn connect_background() -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel::<DaemonCommand>();
        let (event_tx, event_rx) = mpsc::channel::<DaemonEvent>();
        #[cfg(unix)]
        {
            thread::Builder::new()
                .name("gizlet-bt-remote-ipc".into())
                .spawn(move || run_ipc_client(SOCKET_PATH, cmd_rx, event_tx))
                .ok();
        }
        #[cfg(not(unix))]
        let _ = (cmd_rx, event_tx);
        Self { cmd_tx, event_rx }
    }

    #[doc(hidden)]
    pub fn loopback_for_test() -> (Self, mpsc::Receiver<DaemonCommand>, mpsc::Sender<DaemonEvent>) {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (event_tx, event_rx) = mpsc::channel();
        (Self { cmd_tx, event_rx }, cmd_rx, event_tx)
    }

    pub fn send(&self, cmd: DaemonCommand) {
        let _ = self.cmd_tx.send(cmd);
    }

    pub fn try_recv(&self) -> Option<DaemonEvent> {
        self.event_rx.try_recv().ok()
    }
}

/// Sends a one-shot JSON-line command to `/run/gizlet/bt-remote.sock` if active.
pub fn send_one_shot(cmd: &DaemonCommand) {
    #[cfg(not(unix))]
    {
        let _ = cmd;
    }
    #[cfg(unix)]
    {
        let Ok(mut stream) = UnixStream::connect(SOCKET_PATH) else {
            return;
        };
        if let Ok(mut line) = serde_json::to_string(cmd) {
            line.push('\n');
            let _ = stream.write_all(line.as_bytes());
        }
    }
}

#[cfg(unix)]
fn run_ipc_client(
    sock_path: &str,
    cmd_rx: mpsc::Receiver<DaemonCommand>,
    event_tx: mpsc::Sender<DaemonEvent>,
) {
    let mut last_swap_ab: Option<bool> = None;
    let mut last_text_mode: Option<(bool, u64)> = None;

    loop {
        match UnixStream::connect(sock_path) {
            Ok(mut stream) => {
                // Re-sync cached launcher state immediately after connect/reconnect.
                if let Some(s) = last_swap_ab {
                    let _ = write_cmd(&mut stream, &DaemonCommand::SetSwapAb { swap_ab: s });
                }
                if let Some((active, session_id)) = last_text_mode {
                    let _ = write_cmd(
                        &mut stream,
                        &DaemonCommand::SetTextMode { active, session_id },
                    );
                }

                let Ok(reader_stream) = stream.try_clone() else {
                    thread::sleep(Duration::from_secs(2));
                    continue;
                };
                let (dead_tx, dead_rx) = mpsc::channel::<()>();
                let ev_tx = event_tx.clone();
                let r_join = thread::Builder::new()
                    .name("gizlet-bt-remote-ev".into())
                    .spawn(move || {
                        let mut reader = BufReader::new(reader_stream);
                        let mut line = String::new();
                        loop {
                            line.clear();
                            match reader.read_line(&mut line) {
                                Ok(0) | Err(_) => break,
                                Ok(_) => {
                                    if let Ok(ev) = serde_json::from_str::<DaemonEvent>(line.trim()) {
                                        if ev_tx.send(ev).is_err() {
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                        let _ = dead_tx.send(());
                    })
                    .ok();

                loop {
                    if dead_rx.try_recv().is_ok() {
                        break;
                    }
                    match cmd_rx.recv_timeout(Duration::from_millis(250)) {
                        Ok(cmd) => {
                            match &cmd {
                                DaemonCommand::SetSwapAb { swap_ab } => last_swap_ab = Some(*swap_ab),
                                DaemonCommand::SetTextMode { active, session_id } => {
                                    last_text_mode = Some((*active, *session_id))
                                }
                                _ => {}
                            }
                            if write_cmd(&mut stream, &cmd).is_err() {
                                break;
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => return,
                    }
                }
                drop(stream);
                if let Some(j) = r_join {
                    let _ = j.join();
                }
            }
            Err(_) => {
                // Drain pending commands while offline so latest swap_ab/text_mode aren't lost.
                match cmd_rx.recv_timeout(Duration::from_secs(2)) {
                    Ok(cmd) => match cmd {
                        DaemonCommand::SetSwapAb { swap_ab } => last_swap_ab = Some(swap_ab),
                        DaemonCommand::SetTextMode { active, session_id } => {
                            last_text_mode = Some((active, session_id))
                        }
                        _ => {}
                    },
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                }
            }
        }
    }
}

#[cfg(unix)]
fn write_cmd(stream: &mut UnixStream, cmd: &DaemonCommand) -> std::io::Result<()> {
    let mut line = serde_json::to_string(cmd).map_err(std::io::Error::other)?;
    line.push('\n');
    stream.write_all(line.as_bytes())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn ipc_roundtrips_commands_and_events() {
        let dir = std::env::temp_dir().join(format!("gizlet-ipc-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("bt-remote.sock");
        let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();

        let srv = thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(conn.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let cmd: DaemonCommand = serde_json::from_str(line.trim()).unwrap();
            assert_eq!(cmd, DaemonCommand::CaptureStart { mac: "AA:BB:CC:11:22:33".into() });

            let mut ev = serde_json::to_string(&DaemonEvent::Key {
                mac: "AA:BB:CC:11:22:33".into(),
                code: 139,
                name: "KEY_MENU".into(),
                scan: Some("c0040".into()),
            })
            .unwrap();
            ev.push('\n');
            conn.write_all(ev.as_bytes()).unwrap();
        });

        let mut client = UnixStream::connect(&sock).unwrap();
        write_cmd(&mut client, &DaemonCommand::CaptureStart { mac: "AA:BB:CC:11:22:33".into() }).unwrap();
        let mut r = BufReader::new(client);
        let mut ev_line = String::new();
        r.read_line(&mut ev_line).unwrap();
        let ev: DaemonEvent = serde_json::from_str(ev_line.trim()).unwrap();
        assert_eq!(
            ev,
            DaemonEvent::Key {
                mac: "AA:BB:CC:11:22:33".into(),
                code: 139,
                name: "KEY_MENU".into(),
                scan: Some("c0040".into()),
            }
        );
        srv.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
