//! Main event loop of `gizlet bt-remote serve`:
//! - Hotplug watches `/dev/input` (`inotify` + startup scan) for `BUS_BLUETOOTH` devices
//! - Groups remote evdev nodes by `EVIOCGUNIQ` MAC, `EVIOCGRAB`s ONLY enabled remotes
//!   without relative pointer axes (`REL_X/REL_Y`), and creates/destroys the virtual
//!   `/dev/uhid` gamepad on demand only while at least one grabbed remote is connected
//! - Bypasses ungrabbed keyboard volume keys to `@gizlet-volume-cmd`
//! - Manages `/run/gizlet/power.sock` screen-off lease & anti-mistouch swallow
//! - Coordinates ATVV voice mic/dictation (`atvv.rs`) and `/run/gizlet/bt-remote.sock` IPC

use super::config::{
    canonical_mac, PowerKeyAction, RemoteConfig, RemoteTarget,
};
use super::keymap::{
    compensate_swap_ab, key_name, resolve_key, PhysicalButton, BUS_BLUETOOTH, EV_KEY, EV_MSC,
    EV_SYN, KEY_MUTE, KEY_VOLUMEDOWN, KEY_VOLUMEUP, MSC_SCAN, SYN_DROPPED, SYN_REPORT,
};
#[cfg(any(target_os = "linux", test))]
use super::DaemonEvent;
#[cfg(target_os = "linux")]
use super::{
    atvv::{self, AtvvCmd, AtvvHandle},
    keymap::{EV_REL, KEY_A, REL_X, REL_Y},
    uhid::UhidGamepad,
    DaemonCommand, SOCKET_PATH, VOLUME_CMD_SOCKET_NAME,
};
#[cfg(test)]
use super::keymap::KEY_POWER;
use std::collections::{BTreeSet, HashMap, HashSet};
#[cfg(target_os = "linux")]
use std::fs;
use std::io::Write;
#[cfg(target_os = "linux")]
use std::os::linux::net::SocketAddrExt;
#[cfg(target_os = "linux")]
use std::os::unix::net::{SocketAddr, UnixDatagram, UnixListener};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
#[cfg(target_os = "linux")]
use std::sync::Arc;
#[cfg(any(target_os = "linux", test))]
use std::sync::Mutex;
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

const POWER_SOCK_PATH: &str = "/run/gizlet/power.sock";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvdevCaps {
    pub bus: u16,
    pub uniq: String,
    pub name: String,
    pub has_rel_xy: bool,
    pub has_key_a: bool,
    pub has_gamepad_btn: bool,
    pub has_volume_keys: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeRole {
    Ignore,
    RemoteGrab,
    KeyboardVolumePassThrough,
}

/// Reconciles an already-open node's role against updated BlueZ discovery / config.
/// Returns `Some(new_role)` to retain the node or `None` to close it, along with
/// any router release effects caused by resetting or dropping the old role.
pub fn reconcile_open_node<F>(
    node_id: u64,
    current_role: NodeRole,
    caps: &EvdevCaps,
    router: &mut KeyRouter,
    discovered_remotes: &HashSet<String>,
    mut set_grab: F,
) -> (Option<NodeRole>, Vec<RouterEffect>)
where
    F: FnMut(bool) -> bool,
{
    let desired_role = classify_evdev_node(caps, &router.cfg, discovered_remotes);
    if desired_role == current_role {
        return (Some(current_role), Vec::new());
    }
    let effects = router.remove_node(node_id);
    match desired_role {
        NodeRole::Ignore => {
            if current_role == NodeRole::RemoteGrab {
                let _ = set_grab(false);
            }
            (None, effects)
        }
        NodeRole::RemoteGrab => {
            if !set_grab(true) {
                return (None, effects);
            }
            router.register_node(node_id, &caps.uniq);
            (Some(NodeRole::RemoteGrab), effects)
        }
        NodeRole::KeyboardVolumePassThrough => {
            if current_role == NodeRole::RemoteGrab {
                let _ = set_grab(false);
            }
            router.register_node(node_id, &caps.uniq);
            (Some(NodeRole::KeyboardVolumePassThrough), effects)
        }
    }
}

/// Classifies a Bluetooth evdev node cleanly:
/// - Never grabs mice/air-mouse pointer nodes (`has_rel_xy`), gamepads, or keyboards.
/// - Grabs enabled remote HID nodes (`is_remote_mac` true & `!has_rel_xy`).
/// - Listens passively (no grab) to non-gamepad keyboards/media devices with volume keys.
pub fn classify_evdev_node(
    caps: &EvdevCaps,
    cfg: &RemoteConfig,
    discovered_remotes: &HashSet<String>,
) -> NodeRole {
    if caps.bus != BUS_BLUETOOTH || caps.uniq.is_empty() || caps.has_rel_xy {
        return NodeRole::Ignore;
    }
    let mac = canonical_mac(&caps.uniq);
    let enabled_in_cfg = cfg.get(&mac).map(|d| d.enabled);
    let is_known_remote = enabled_in_cfg.unwrap_or_else(|| discovered_remotes.contains(&mac));
    if is_known_remote {
        return NodeRole::RemoteGrab;
    }
    if enabled_in_cfg == Some(false) {
        return NodeRole::Ignore;
    }
    if !caps.has_gamepad_btn && caps.has_volume_keys {
        return NodeRole::KeyboardVolumePassThrough;
    }
    NodeRole::Ignore
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RouterEffect {
    UpdateUhid(BTreeSet<PhysicalButton>),
    VolumeCmd(u8),
    PowerKey(PowerKeyAction),
    VoiceStart(String),
    VoiceStop(String),
    LearnedKey {
        mac: String,
        code: u16,
        name: String,
        scan: Option<String>,
    },
}

/// Pure, testable multi-node key merger, latch tracker, and anti-mistouch state machine.
pub struct KeyRouter {
    pub swap_ab: bool,
    pub screen_off: bool,
    pub capture_mac: Option<String>,
    pub(crate) cfg: RemoteConfig,
    atvv_macs: HashSet<String>,
    // Track per (node_id, evdev_key_code) which physical button is currently held
    latched: HashMap<(u64, u16), PhysicalButton>,
    // Pending MSC_SCAN code inside current evdev packet per node_id
    pending_scan: HashMap<u64, u32>,
    // Track nodes -> MAC for disconnect cleanup
    node_macs: HashMap<u64, String>,
    // Track resolved press targets per (node_id, evdev_key_code) so repeats/releases honor learned scan overrides
    pressed_targets: HashMap<(u64, u16), RemoteTarget>,
    // Held voice PTT keys per MAC so release ends ATVV cleanly
    voice_held: HashSet<String>,
}

impl KeyRouter {
    pub fn new(cfg: RemoteConfig, swap_ab: bool) -> Self {
        Self {
            swap_ab,
            screen_off: false,
            capture_mac: None,
            cfg,
            atvv_macs: HashSet::new(),
            latched: HashMap::new(),
            pending_scan: HashMap::new(),
            node_macs: HashMap::new(),
            pressed_targets: HashMap::new(),
            voice_held: HashSet::new(),
        }
    }

    pub fn set_config(&mut self, cfg: RemoteConfig) -> Vec<RouterEffect> {
        self.cfg = cfg;
        // Release any held buttons for MACs that were disabled
        let disabled: Vec<(u64, u16)> = self
            .latched
            .keys()
            .copied()
            .filter(|(nid, _)| {
                self.node_macs
                    .get(nid)
                    .is_some_and(|mac| self.cfg.get(mac).is_some_and(|d| !d.enabled))
            })
            .collect();
        if disabled.is_empty() {
            return Vec::new();
        }
        for k in disabled {
            self.latched.remove(&k);
        }
        vec![RouterEffect::UpdateUhid(self.aggregate_buttons())]
    }

    pub fn set_atvv_macs(&mut self, macs: HashSet<String>) {
        self.atvv_macs = macs;
    }

    pub fn set_swap_ab(&mut self, swap_ab: bool) -> Vec<RouterEffect> {
        self.swap_ab = swap_ab;
        Vec::new()
    }

    pub fn register_node(&mut self, node_id: u64, mac: &str) {
        self.node_macs.insert(node_id, canonical_mac(mac));
    }

    fn reset_node_state(&mut self, node_id: u64, remove_mac: bool) -> Vec<RouterEffect> {
        self.pending_scan.remove(&node_id);
        let had_voice = self
            .pressed_targets
            .iter()
            .any(|((nid, _), target)| *nid == node_id && *target == RemoteTarget::ActionVoice);
        self.pressed_targets.retain(|(nid, _), _| *nid != node_id);
        let mac = if remove_mac {
            self.node_macs.remove(&node_id)
        } else {
            self.node_macs.get(&node_id).cloned()
        };
        let before = self.latched.len();
        self.latched.retain(|(nid, _), _| *nid != node_id);
        let mut effects = Vec::new();
        if self.latched.len() != before {
            effects.push(RouterEffect::UpdateUhid(self.aggregate_buttons()));
        }
        if let Some(m) = mac {
            let stop_voice = if remove_mac {
                !self.node_macs.values().any(|other| other == &m)
            } else {
                had_voice
            };
            if stop_voice && self.voice_held.remove(&m) {
                effects.push(RouterEffect::VoiceStop(m));
            }
        }
        effects
    }

    pub fn remove_node(&mut self, node_id: u64) -> Vec<RouterEffect> {
        self.reset_node_state(node_id, true)
    }

    pub fn aggregate_buttons(&self) -> BTreeSet<PhysicalButton> {
        self.latched.values().copied().collect()
    }

    pub fn clear_all(&mut self) -> Vec<RouterEffect> {
        if self.latched.is_empty() {
            return Vec::new();
        }
        self.latched.clear();
        vec![RouterEffect::UpdateUhid(BTreeSet::new())]
    }

    /// Processes a single evdev event for a grabbed remote node OR a passive volume keyboard node.
    pub fn handle_event(
        &mut self,
        node_id: u64,
        role: NodeRole,
        ev_type: u16,
        code: u16,
        value: i32,
    ) -> Vec<RouterEffect> {
        if role == NodeRole::KeyboardVolumePassThrough {
            if ev_type == EV_KEY && (value == 1 || value == 2) {
                if let Some(cmd) = volume_cmd_for_key(code, value == 2) {
                    return vec![RouterEffect::VolumeCmd(cmd)];
                }
            }
            return Vec::new();
        }
        if role != NodeRole::RemoteGrab {
            return Vec::new();
        }

        if ev_type == EV_MSC && code == MSC_SCAN {
            self.pending_scan.insert(node_id, value as u32);
            return Vec::new();
        }
        if ev_type == EV_SYN && code == SYN_DROPPED {
            // Evdev ring overflow (common around suspend/resume): release any latched
            // buttons or voice hold from this node while keeping it registered.
            return self.reset_node_state(node_id, false);
        }
        if ev_type == EV_SYN && code == SYN_REPORT {
            self.pending_scan.remove(&node_id);
            return Vec::new();
        }
        if ev_type != EV_KEY {
            return Vec::new();
        }

        let scan = if value == 1 {
            self.pending_scan.remove(&node_id)
        } else {
            None
        };
        let Some(mac) = self.node_macs.get(&node_id).cloned() else {
            return Vec::new();
        };

        // If Key Learning mode is active for this remote MAC, report press without triggering UHID actions.
        if value == 1 && self.capture_mac.as_deref() == Some(mac.as_str()) {
            let scan_hex = scan.map(|s| format!("{s:x}"));
            return vec![RouterEffect::LearnedKey {
                mac,
                code,
                name: key_name(code),
                scan: scan_hex,
            }];
        }

        let dev_cfg = self.cfg.get(&mac).cloned().unwrap_or_default();
        let has_atvv = self.atvv_macs.contains(&mac);

        if value == 0 {
            let active_target = self.pressed_targets.remove(&(node_id, code));
            let mut effects = Vec::new();
            if self.latched.remove(&(node_id, code)).is_some() {
                effects.push(RouterEffect::UpdateUhid(self.aggregate_buttons()));
            }
            if active_target == Some(RemoteTarget::ActionVoice) && self.voice_held.remove(&mac) {
                effects.push(RouterEffect::VoiceStop(mac));
            }
            return effects;
        }

        // Repeat events (`value == 2`) reuse the press-resolved target so learned scan overrides
        // stay consistent and never fall back to default volume actions (mute never autorepeats).
        if value == 2 {
            if let Some(&target) = self.pressed_targets.get(&(node_id, code)) {
                if !self.screen_off {
                    if let Some(cmd) = volume_cmd_for_target(target, true) {
                        return vec![RouterEffect::VolumeCmd(cmd)];
                    }
                }
            }
            return Vec::new();
        }

        // Press (`value == 1`)
        let target = resolve_key(&dev_cfg, code, scan, has_atvv);
        if target == RemoteTarget::ActionPower {
            self.pressed_targets.insert((node_id, code), target);
            return vec![RouterEffect::PowerKey(dev_cfg.power_action)];
        }
        // Anti-mistouch: while blanked by remote power lease, ignore all non-power remote keys.
        if self.screen_off {
            return Vec::new();
        }
        self.pressed_targets.insert((node_id, code), target);

        match target {
            RemoteTarget::Gamepad(btn) => {
                let phys = compensate_swap_ab(btn, self.swap_ab);
                self.latched.insert((node_id, code), phys);
                vec![RouterEffect::UpdateUhid(self.aggregate_buttons())]
            }
            RemoteTarget::ActionVolumeUp => vec![RouterEffect::VolumeCmd(b'U')],
            RemoteTarget::ActionVolumeDown => vec![RouterEffect::VolumeCmd(b'D')],
            RemoteTarget::ActionVolumeMute => vec![RouterEffect::VolumeCmd(b'M')],
            RemoteTarget::ActionVoice => {
                self.voice_held.insert(mac.clone());
                vec![RouterEffect::VoiceStart(mac)]
            }
            RemoteTarget::ActionPower | RemoteTarget::None => Vec::new(),
        }
    }
}

fn volume_cmd_for_key(code: u16, is_repeat: bool) -> Option<u8> {
    match code {
        KEY_VOLUMEUP => Some(b'U'),
        KEY_VOLUMEDOWN => Some(b'D'),
        KEY_MUTE if !is_repeat => Some(b'M'),
        _ => None,
    }
}

fn volume_cmd_for_target(target: RemoteTarget, is_repeat: bool) -> Option<u8> {
    match target {
        RemoteTarget::ActionVolumeUp => Some(b'U'),
        RemoteTarget::ActionVolumeDown => Some(b'D'),
        RemoteTarget::ActionVolumeMute if !is_repeat => Some(b'M'),
        _ => None,
    }
}

#[cfg(any(target_os = "linux", test))]
fn find_active_volume_service_from_units(output: &str) -> Option<String> {
    output.lines().find_map(|line| {
        let unit = line.split_whitespace().next()?;
        (unit.starts_with("gizlet-volume-keys@") && unit.ends_with(".service"))
            .then(|| unit.to_string())
    })
}

#[cfg(target_os = "linux")]
fn find_gpio_volume_keys_node() -> Option<String> {
    if let Ok(resolved) = fs::canonicalize("/dev/input/gizlet-volume-keys") {
        if let Some(path) = resolved.to_str() {
            return Some(path.to_string());
        }
    }
    for entry in fs::read_dir("/sys/class/input").ok()?.flatten() {
        let fname = entry.file_name();
        let Some(ev_name) = fname.to_str() else { continue };
        if !ev_name.starts_with("event") {
            continue;
        }
        let Ok(dev_name) = fs::read_to_string(entry.path().join("device/name")) else {
            continue;
        };
        if matches!(dev_name.trim(), "gpio-keys-vol" | "gpio-keys-volume") {
            return Some(format!("/dev/input/{ev_name}"));
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn ensure_compatible_volume_listener() -> bool {
    use std::process::{Command, Stdio};
    static LAST_RECOVERY: Mutex<Option<Instant>> = Mutex::new(None);
    {
        let mut last = LAST_RECOVERY.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_some_and(|t| t.elapsed() < Duration::from_secs(4)) {
            return false;
        }
        *last = Some(Instant::now());
    }

    // Prefer restarting the active udev-bound unit so `/usr/lib/gizlet/launcher-release start --volume-keys ...`
    // re-execs with the OTA/trial candidate CLI that binds `@gizlet-volume-cmd`.
    let mut active_cmd = Command::new("systemctl");
    active_cmd
        .args(["list-units", "--type=service", "--state=active", "--no-legend", "--plain", "gizlet-volume-keys@*.service"]);
    let active_unit = gizlet_base::process::isolate_child(&mut active_cmd)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| find_active_volume_service_from_units(&String::from_utf8_lossy(&o.stdout)));

    if let Some(unit) = active_unit {
        let mut restart_cmd = Command::new("systemctl");
        restart_cmd
            .args(["restart", &unit])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let _ = gizlet_base::process::isolate_child(&mut restart_cmd).status();
        return true;
    }

    let mut ota_cmd = Command::new("systemctl");
    ota_cmd.args(["is-active", "--quiet", "gizlet-ota-volume-keys.service"]);
    let ota_active = gizlet_base::process::isolate_child(&mut ota_cmd)
        .status()
        .is_ok_and(|s| s.success());
    if ota_active {
        let mut restart_ota = Command::new("systemctl");
        restart_ota
            .args(["restart", "gizlet-ota-volume-keys.service"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let _ = gizlet_base::process::isolate_child(&mut restart_ota).status();
        return true;
    }

    let node = find_gpio_volume_keys_node().unwrap_or_else(|| "-".into());
    let release_runner = Path::new("/usr/lib/gizlet/launcher-release");
    let mut cmd = Command::new("systemd-run");
    cmd.args([
        "--quiet",
        "--collect",
        "--unit=gizlet-ota-volume-keys",
        "--property=Restart=on-failure",
        "--property=RestartSec=2",
    ]);
    if release_runner.is_file() {
        cmd.arg(release_runner).args(["start", "--volume-keys", &node]);
    } else if let Ok(self_exe) = std::env::current_exe() {
        cmd.arg(self_exe).args(["--volume-keys", &node]);
    } else {
        cmd.args(["/usr/bin/gizlet", "--volume-keys", &node]);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    gizlet_base::process::isolate_child(&mut cmd)
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VolumeSendStatus {
    Sent,
    QueueFull,
    NoListener,
}

#[cfg(any(target_os = "linux", test))]
fn classify_volume_send(res: std::io::Result<usize>) -> VolumeSendStatus {
    match res {
        Ok(_) => VolumeSendStatus::Sent,
        Err(e)
            if e.kind() == std::io::ErrorKind::WouldBlock
                || e.raw_os_error() == Some(libc::ENOBUFS) =>
        {
            VolumeSendStatus::QueueFull
        }
        Err(_) => VolumeSendStatus::NoListener,
    }
}

#[cfg(target_os = "linux")]
fn spawn_volume_listener_recovery(cmd: u8) {
    let _ = std::thread::Builder::new()
        .name("gizlet-vol-recover".into())
        .spawn(move || {
            if ensure_compatible_volume_listener() {
                if let (Ok(sock), Ok(addr)) = (
                    UnixDatagram::unbound(),
                    SocketAddr::from_abstract_name(VOLUME_CMD_SOCKET_NAME),
                ) {
                    let _ = sock.set_nonblocking(true);
                    for _ in 0..16 {
                        if matches!(
                            classify_volume_send(sock.send_to_addr(&[cmd], &addr)),
                            VolumeSendStatus::Sent | VolumeSendStatus::QueueFull
                        ) {
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(15));
                    }
                }
            }
        });
}

pub fn send_volume_cmd(cmd: u8) {
    #[cfg(target_os = "linux")]
    {
        if let Ok(sock) = UnixDatagram::unbound() {
            let _ = sock.set_nonblocking(true);
            if let Ok(addr) = SocketAddr::from_abstract_name(VOLUME_CMD_SOCKET_NAME) {
                match classify_volume_send(sock.send_to_addr(&[cmd], &addr)) {
                    VolumeSendStatus::Sent | VolumeSendStatus::QueueFull => {}
                    VolumeSendStatus::NoListener => spawn_volume_listener_recovery(cmd),
                }
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = cmd;
}

/// Manages `/run/gizlet/power.sock` screen-off lease (`"screen off\n"` <-> `"release\n"`).
pub struct PowerLease {
    stream: Option<UnixStream>,
    pub screen_off: bool,
    read_buf: String,
}

impl Default for PowerLease {
    fn default() -> Self {
        Self {
            stream: None,
            screen_off: false,
            read_buf: String::new(),
        }
    }
}

impl PowerLease {
    pub fn handle_power_key(&mut self, action: PowerKeyAction) -> bool {
        match action {
            PowerKeyAction::Ignore => false,
            PowerKeyAction::Sleep => {
                #[cfg(target_os = "linux")]
                {
                    let mut cmd = std::process::Command::new("systemctl");
                    cmd.args(["kill", "--signal=USR1", "gizlet-power.service"]);
                    let _ = gizlet_base::process::isolate_child(&mut cmd).status();
                }
                false
            }
            PowerKeyAction::ScreenToggle => {
                if self.screen_off {
                    self.release();
                } else {
                    self.acquire_screen_off(Path::new(POWER_SOCK_PATH));
                }
                self.screen_off
            }
        }
    }

    pub fn acquire_screen_off(&mut self, sock_path: &Path) -> bool {
        if let Ok(mut s) = UnixStream::connect(sock_path) {
            let _ = s.set_write_timeout(Some(std::time::Duration::from_millis(200)));
            if s.write_all(b"screen off\n").is_ok() {
                let _ = s.set_nonblocking(true);
                self.stream = Some(s);
                self.screen_off = true;
                self.read_buf.clear();
                return true;
            }
        }
        false
    }

    /// Sends a one-shot `"screen on\n"` wake request to `gizlet-power` without
    /// acquiring or holding a lease (used when the remote Power key wakes a
    /// screen blanked by background playback or another app's lease).
    pub fn request_screen_on(&self, sock_path: &Path) -> bool {
        if let Ok(mut s) = UnixStream::connect(sock_path) {
            let _ = s.set_write_timeout(Some(std::time::Duration::from_millis(200)));
            return s.write_all(b"screen on\n").is_ok();
        }
        false
    }

    pub fn release(&mut self) {
        if let Some(mut s) = self.stream.take() {
            let _ = s.write_all(b"release\n");
        }
        self.screen_off = false;
        self.read_buf.clear();
    }

    /// Reads any `"power\n"` or `"battery-low\n"` notifications from `gizlet-power`.
    /// Returns `true` if `screen_off` changed from `true` -> `false`.
    pub fn poll_updates(&mut self) -> bool {
        use std::io::Read;
        let Some(ref mut s) = self.stream else {
            return false;
        };
        let mut buf = [0u8; 128];
        loop {
            match s.read(&mut buf) {
                Ok(0) => {
                    self.stream = None;
                    let was = self.screen_off;
                    self.screen_off = false;
                    self.read_buf.clear();
                    return was;
                }
                Ok(n) => {
                    self.read_buf.push_str(&String::from_utf8_lossy(&buf[..n]));
                    while let Some(pos) = self.read_buf.find('\n') {
                        let line = self.read_buf[..pos].trim().to_string();
                        self.read_buf.drain(..=pos);
                        if line == "power" || line == "battery-low" {
                            self.release();
                            return true;
                        }
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return false,
                Err(_) => {
                    self.stream = None;
                    let was = self.screen_off;
                    self.screen_off = false;
                    return was;
                }
            }
        }
    }
}

#[cfg(any(target_os = "linux", test))]
struct IpcHub {
    clients: Mutex<Vec<(u64, UnixStream)>>,
}

#[cfg(any(target_os = "linux", test))]
impl IpcHub {
    fn new() -> Self {
        Self {
            clients: Mutex::new(Vec::new()),
        }
    }

    fn insert(&self, id: u64, stream: UnixStream) {
        if let Ok(mut guard) = self.clients.lock() {
            guard.push((id, stream));
        }
    }

    fn remove(&self, id: u64) {
        if let Ok(mut guard) = self.clients.lock() {
            guard.retain(|(cid, _)| *cid != id);
        }
    }

    fn broadcast(&self, ev: &DaemonEvent) {
        let Ok(mut line) = serde_json::to_string(ev) else {
            return;
        };
        line.push('\n');
        let bytes = line.as_bytes();
        if let Ok(mut guard) = self.clients.lock() {
            guard.retain_mut(|(_, stream)| stream.write_all(bytes).is_ok());
        }
    }
}

#[cfg(any(target_os = "linux", test))]
#[derive(Default)]
struct ClientOwnership {
    capture_owner: Option<u64>,
    text_owner: Option<u64>,
}

#[cfg(any(target_os = "linux", test))]
impl ClientOwnership {
    fn set_capture(&mut self, client_id: u64) {
        self.capture_owner = Some(client_id);
    }

    fn clear_capture(&mut self) {
        self.capture_owner = None;
    }

    fn set_text_mode(&mut self, client_id: u64, active: bool) {
        if active {
            self.text_owner = Some(client_id);
        } else if self.text_owner == Some(client_id) {
            self.text_owner = None;
        }
    }

    /// Returns `(clear_capture, clear_text_mode)` when `client_id` disconnects.
    fn release_client(&mut self, client_id: u64) -> (bool, bool) {
        let clear_capture = if self.capture_owner == Some(client_id) {
            self.capture_owner = None;
            true
        } else {
            false
        };
        let clear_text = if self.text_owner == Some(client_id) {
            self.text_owner = None;
            true
        } else {
            false
        };
        (clear_capture, clear_text)
    }
}

#[cfg(target_os = "linux")]
struct IpcClient {
    id: u64,
    stream: UnixStream,
    buf: String,
}

pub fn run_serve(device_dir: PathBuf) -> std::io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        run_linux_daemon(device_dir)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = device_dir;
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "gizlet bt-remote serve requires Linux",
        ))
    }
}

#[cfg(target_os = "linux")]
static SHUTDOWN_REQUESTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(target_os = "linux")]
extern "C" fn handle_shutdown_signal(_sig: libc::c_int) {
    SHUTDOWN_REQUESTED.store(true, std::sync::atomic::Ordering::Release);
}

#[cfg(target_os = "linux")]
fn install_shutdown_signals() {
    SHUTDOWN_REQUESTED.store(false, std::sync::atomic::Ordering::Release);
    unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = handle_shutdown_signal as *const () as usize;
        libc::sigemptyset(&mut sa.sa_mask);
        // Leave SA_RESTART clear so poll() wakes with EINTR immediately on SIGTERM/SIGINT.
        sa.sa_flags = 0;
        libc::sigaction(libc::SIGTERM, &sa, std::ptr::null_mut());
        libc::sigaction(libc::SIGINT, &sa, std::ptr::null_mut());
    }
}

#[cfg(any(target_os = "linux", test))]
fn has_remote_grab(roles: impl IntoIterator<Item = NodeRole>) -> bool {
    roles.into_iter().any(|role| role == NodeRole::RemoteGrab)
}

/// Owns the virtual `/dev/uhid` gamepad on demand: creates it only while at least
/// one `NodeRole::RemoteGrab` input node is active, and destroys it as soon as none
/// remain so idle Bluetooth adapters do not expose a phantom controller.
#[cfg(any(target_os = "linux", test))]
struct UhidLifecycle<T> {
    device: Option<T>,
    warned_unavailable: bool,
}

#[cfg(any(target_os = "linux", test))]
impl<T> Default for UhidLifecycle<T> {
    fn default() -> Self {
        Self {
            device: None,
            warned_unavailable: false,
        }
    }
}

#[cfg(any(target_os = "linux", test))]
impl<T> UhidLifecycle<T> {
    /// Reconciles the virtual gamepad with whether any `NodeRole::RemoteGrab` node is active.
    /// When a new device is created while buttons are already latched in `KeyRouter` (for
    /// example after a transient `/dev/uhid` creation failure), replays those held buttons
    /// through `replay`.
    /// Returns `Some(err)` on the first creation error in a streak so callers log once instead
    /// of spamming stderr on periodic scans, while still retrying when `/dev/uhid` recovers.
    fn sync<E, C, H, R>(
        &mut self,
        has_grabbed_remote: bool,
        create: C,
        held: H,
        replay: R,
    ) -> Option<E>
    where
        C: FnOnce() -> Result<T, E>,
        H: FnOnce() -> BTreeSet<PhysicalButton>,
        R: FnOnce(&mut T, &BTreeSet<PhysicalButton>),
    {
        if has_grabbed_remote {
            if self.device.is_none() {
                match create() {
                    Ok(mut dev) => {
                        let buttons = held();
                        if !buttons.is_empty() {
                            replay(&mut dev, &buttons);
                        }
                        self.device = Some(dev);
                        self.warned_unavailable = false;
                    }
                    Err(err) => {
                        if !self.warned_unavailable {
                            self.warned_unavailable = true;
                            return Some(err);
                        }
                    }
                }
            }
        } else {
            self.device = None;
            self.warned_unavailable = false;
        }
        None
    }

    fn as_mut(&mut self) -> Option<&mut T> {
        self.device.as_mut()
    }
}

#[cfg(target_os = "linux")]
fn remote_buttons_to_inputd(buttons: &BTreeSet<PhysicalButton>) -> crate::inputd::RemoteGamepadInput {
    let mut out = crate::inputd::RemoteGamepadInput::default();
    let mut hx = 0i8;
    let mut hy = 0i8;
    for &b in buttons {
        match b {
            PhysicalButton::South => out.south = true,
            PhysicalButton::East => out.east = true,
            PhysicalButton::North => out.north = true,
            PhysicalButton::West => out.west = true,
            PhysicalButton::Tl => out.l1 = true,
            PhysicalButton::Tr => out.r1 = true,
            PhysicalButton::Tl2 => out.l2 = true,
            PhysicalButton::Tr2 => out.r2 = true,
            PhysicalButton::Select => out.select = true,
            PhysicalButton::Start => out.start = true,
            PhysicalButton::Mode => out.mode = true,
            PhysicalButton::ThumbL => out.l3 = true,
            PhysicalButton::ThumbR => out.r3 = true,
            PhysicalButton::DpadLeft => hx -= 1,
            PhysicalButton::DpadRight => hx += 1,
            PhysicalButton::DpadUp => hy -= 1,
            PhysicalButton::DpadDown => hy += 1,
        }
    }
    out.hat_x = hx.clamp(-1, 1);
    out.hat_y = hy.clamp(-1, 1);
    out
}

#[cfg(target_os = "linux")]
fn sync_uhid(
    uhid: &mut UhidLifecycle<UhidGamepad>,
    nodes: &HashMap<PathBuf, OpenEvdev>,
    router: &KeyRouter,
) {
    let active = has_remote_grab(nodes.values().map(|n| n.role));
    // Prefer injecting directly into gizlet-inputd when its daemon socket is live so
    // Bluetooth remotes share canonical slot 0 without spawning a duplicate UHID gamepad.
    if Path::new(crate::inputd::SOCKET_PATH).exists() {
        let state = active.then(|| remote_buttons_to_inputd(&router.aggregate_buttons()));
        if crate::inputd::send_command_oneshot(&crate::inputd::InputdCommand::InjectRemote { state }) {
            let _ = uhid.sync(false, UhidGamepad::create, BTreeSet::new, |_, _| {});
            return;
        }
    }
    if let Some(err) = uhid.sync(
        active,
        UhidGamepad::create,
        || router.aggregate_buttons(),
        |pad, buttons| {
            let _ = pad.send_report(buttons);
        },
    ) {
        eprintln!("gizlet-bt-remote: /dev/uhid unavailable: {err}");
    }
}

#[cfg(target_os = "linux")]
fn run_linux_daemon(device_dir: PathBuf) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;

    install_shutdown_signals();

    const MAX_IPC_CLIENTS: usize = 16;
    const MAX_IPC_LINE_BYTES: usize = 64 * 1024;

    let sock_path = Path::new(SOCKET_PATH);
    if let Some(parent) = sock_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let _ = fs::remove_file(sock_path);
    let old_umask = unsafe { libc::umask(0o177) };
    let bind_res = UnixListener::bind(sock_path);
    unsafe { libc::umask(old_umask) };
    let listener = bind_res?;
    listener.set_nonblocking(true)?;
    fs::set_permissions(sock_path, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;

    let hub = Arc::new(IpcHub::new());
    let emit: Arc<dyn Fn(DaemonEvent) + Send + Sync> = {
        let h = Arc::clone(&hub);
        Arc::new(move |ev| h.broadcast(&ev))
    };

    let cfg = RemoteConfig::load(&device_dir);
    let input_config = gizlet_device_input::InputConfig::load();
    let swap_ab = gizlet_device::input_resolve::effective_swap_ab(&input_config, gizlet_base::settings::current().swap_ab);
    let mut router = KeyRouter::new(cfg.clone(), swap_ab);
    let atvv = atvv::spawn(device_dir.clone(), cfg, Arc::clone(&emit));
    let mut uhid = UhidLifecycle::<UhidGamepad>::default();
    let mut power = PowerLease::default();
    let mut screen_watch = gizlet_device::awake::ScreenWatch::connect_default();
    let mut atvv_screen_off = power.screen_off || screen_watch.screen_off;
    if atvv_screen_off {
        atvv.send(AtvvCmd::SetScreenOff(true));
    }
    let mut discovered_remotes = refresh_bluez_remote_macs(&atvv);
    let mut nodes: HashMap<PathBuf, OpenEvdev> = HashMap::new();
    let mut next_node_id = 1u64;
    let mut inotify = InotifyInput::open().ok();
    let mut clients: Vec<IpcClient> = Vec::new();
    let mut next_client_id = 1u64;
    let mut ownership = ClientOwnership::default();
    let mut last_discovery_poll = Instant::now() - Duration::from_secs(60);

    let eff = scan_input_nodes(
        &mut nodes,
        &mut next_node_id,
        &mut router,
        &discovered_remotes,
        true,
    );
    apply_effects(eff, &mut uhid, &mut power, &mut router, &atvv, &emit, screen_watch.screen_off);
    sync_uhid(&mut uhid, &nodes, &router);

    loop {
        if SHUTDOWN_REQUESTED.load(std::sync::atomic::Ordering::Acquire) {
            break;
        }
        screen_watch.reconnect_if_needed();
        if last_discovery_poll.elapsed() >= Duration::from_secs(4) {
            last_discovery_poll = Instant::now();
            discovered_remotes = refresh_bluez_remote_macs(&atvv);
            // Refresh any newly-discovered nodes or newly-connected devices
            let eff = scan_input_nodes(
                &mut nodes,
                &mut next_node_id,
                &mut router,
                &discovered_remotes,
                false,
            );
            apply_effects(eff, &mut uhid, &mut power, &mut router, &atvv, &emit, screen_watch.screen_off);
            sync_uhid(&mut uhid, &nodes, &router);
        }

        // Only the built-in Launcher may control remotes.
        while let Ok((stream, _)) = listener.accept() {
            if clients.len() >= MAX_IPC_CLIENTS {
                continue;
            }
            if !matches!(gizlet_base::users::peer_uid(&stream), Ok(0)) || stream.set_nonblocking(true).is_err() {
                continue;
            }
            let id = next_client_id;
            next_client_id += 1;
            if let Ok(dup) = stream.try_clone() {
                hub.insert(id, dup);
            }
            clients.push(IpcClient {
                id,
                stream,
                buf: String::new(),
            });
        }

        // Poll fds (inotify + evdev nodes + IPC readers + power lease/screen-watch sockets)
        let mut pollfds: Vec<libc::pollfd> = Vec::new();
        pollfds.push(libc::pollfd {
            fd: listener.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        });
        let inotify_idx = inotify.as_ref().map(|ino| {
            let idx = pollfds.len();
            pollfds.push(libc::pollfd {
                fd: ino.fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            });
            idx
        });
        let power_idx = power.stream.as_ref().map(|ps| {
            let idx = pollfds.len();
            pollfds.push(libc::pollfd {
                fd: ps.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            });
            idx
        });
        let screen_watch_idx = screen_watch.raw_fd().map(|fd| {
            let idx = pollfds.len();
            pollfds.push(libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            });
            idx
        });
        let node_paths: Vec<PathBuf> = nodes.keys().cloned().collect();
        let node_start = pollfds.len();
        for p in &node_paths {
            pollfds.push(libc::pollfd {
                fd: nodes[p].file.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            });
        }
        let client_start = pollfds.len();
        for c in &clients {
            pollfds.push(libc::pollfd {
                fd: c.stream.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            });
        }

        let rc = unsafe { libc::poll(pollfds.as_mut_ptr(), pollfds.len() as _, 500) };
        if SHUTDOWN_REQUESTED.load(std::sync::atomic::Ordering::Acquire) {
            break;
        }
        if rc < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
            continue;
        }

        if let Some(p_idx) = power_idx {
            if pollfds[p_idx].revents != 0 && power.poll_updates() {
                router.screen_off = power.screen_off;
            }
        }
        if let Some(sw_idx) = screen_watch_idx {
            if pollfds[sw_idx].revents != 0 && screen_watch.poll_read() == Some(true) {
                // External screen-off (background playback or suspend): release any
                // latched buttons at the transition while keeping `router.screen_off`
                // tied strictly to our own lock lease so volume keys and wake presses
                // remain usable during screen-off playback.
                let clear_eff = router.clear_all();
                apply_effects(clear_eff, &mut uhid, &mut power, &mut router, &atvv, &emit, screen_watch.screen_off);
            }
        }
        let next_atvv_screen_off = power.screen_off || screen_watch.screen_off;
        if next_atvv_screen_off != atvv_screen_off {
            atvv_screen_off = next_atvv_screen_off;
            atvv.send(AtvvCmd::SetScreenOff(atvv_screen_off));
        }

        // Sync discovered ATVV macs into router and upgrade already-open nodes immediately.
        if let Ok(guard) = atvv_macs_snapshot(&atvv) {
            let new_atvv: Vec<String> = guard
                .iter()
                .filter(|m| !discovered_remotes.contains(*m))
                .cloned()
                .collect();
            router.set_atvv_macs(guard);
            if !new_atvv.is_empty() {
                discovered_remotes.extend(new_atvv);
                let eff = scan_input_nodes(
                    &mut nodes,
                    &mut next_node_id,
                    &mut router,
                    &discovered_remotes,
                    false,
                );
                apply_effects(eff, &mut uhid, &mut power, &mut router, &atvv, &emit, screen_watch.screen_off);
                sync_uhid(&mut uhid, &nodes, &router);
            }
        }

        // Handle evdev events BEFORE IPC Reload so `node_paths`/`pollfds` stay in sync with `nodes`.
        let mut dead_paths = Vec::new();
        for (i, path) in node_paths.iter().enumerate() {
            let rev = pollfds[node_start + i].revents;
            if rev == 0 {
                continue;
            }
            let Some(node) = nodes.get_mut(path) else {
                continue;
            };
            let mut ev_buf = [libc::input_event {
                time: libc::timeval { tv_sec: 0, tv_usec: 0 },
                type_: 0,
                code: 0,
                value: 0,
            }; 32];
            let fd = node.file.as_raw_fd();
            let n = unsafe {
                libc::read(
                    fd,
                    ev_buf.as_mut_ptr().cast(),
                    std::mem::size_of_val(&ev_buf),
                )
            };
            if n <= 0 {
                if n < 0 {
                    let kind = std::io::Error::last_os_error().kind();
                    if matches!(kind, std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted) {
                        continue;
                    }
                }
                dead_paths.push(path.clone());
                continue;
            }
            let count = (n as usize) / std::mem::size_of::<libc::input_event>();
            for ev in &ev_buf[..count] {
                let effects = router.handle_event(node.id, node.role, ev.type_, ev.code, ev.value);
                apply_effects(effects, &mut uhid, &mut power, &mut router, &atvv, &emit, screen_watch.screen_off);
            }
        }
        if !dead_paths.is_empty() {
            for p in dead_paths {
                if let Some(old) = nodes.remove(&p) {
                    let effects = router.remove_node(old.id);
                    apply_effects(effects, &mut uhid, &mut power, &mut router, &atvv, &emit, screen_watch.screen_off);
                }
            }
            sync_uhid(&mut uhid, &nodes, &router);
        }

        // Handle IPC client commands after evdev events so Reload safely rebuilds `nodes`.
        let mut drop_clients = Vec::new();
        for (i, client) in clients.iter_mut().enumerate() {
            let rev = pollfds[client_start + i].revents;
            if rev == 0 {
                continue;
            }
            use std::io::Read;
            let mut tmp = [0u8; 1024];
            match client.stream.read(&mut tmp) {
                Ok(0) => drop_clients.push(i),
                Ok(n) => {
                    client.buf.push_str(&String::from_utf8_lossy(&tmp[..n]));
                    if client.buf.len() > MAX_IPC_LINE_BYTES {
                        drop_clients.push(i);
                        continue;
                    }
                    while let Some(nl) = client.buf.find('\n') {
                        let line = client.buf[..nl].trim().to_string();
                        client.buf.drain(..=nl);
                        if line.is_empty() {
                            continue;
                        }
                        if let Ok(cmd) = serde_json::from_str::<DaemonCommand>(&line) {
                            handle_ipc_cmd(
                                client.id,
                                cmd,
                                &device_dir,
                                &mut router,
                                &mut ownership,
                                &atvv,
                                &mut nodes,
                                &mut next_node_id,
                                &discovered_remotes,
                                &mut uhid,
                                &mut power,
                                &emit,
                                screen_watch.screen_off,
                            );
                        }
                    }
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                    ) => {}
                Err(_) => drop_clients.push(i),
            }
        }
        for i in drop_clients.into_iter().rev() {
            let client = clients.remove(i);
            hub.remove(client.id);
            let (clear_capture, clear_text) = ownership.release_client(client.id);
            if clear_capture {
                router.capture_mac = None;
            }
            if clear_text {
                atvv.send(AtvvCmd::SetTextMode {
                    active: false,
                    session_id: 0,
                });
            }
        }

        if let Some(ino_idx) = inotify_idx {
            if pollfds[ino_idx].revents != 0 {
                if let Some(ref mut ino) = inotify {
                    ino.drain();
                }
                discovered_remotes = refresh_bluez_remote_macs(&atvv);
                let eff = scan_input_nodes(
                    &mut nodes,
                    &mut next_node_id,
                    &mut router,
                    &discovered_remotes,
                    false,
                );
                apply_effects(eff, &mut uhid, &mut power, &mut router, &atvv, &emit, screen_watch.screen_off);
                sync_uhid(&mut uhid, &nodes, &router);
            }
        }
    }

    // Orderly shutdown: flush UHID zero report + destroy, clear any injected inputd state,
    // remove bt-remote.sock, and stop+join ATVV so PwMicWriter::drop tears down gizlet_atvv_mic cleanly.
    if Path::new(crate::inputd::SOCKET_PATH).exists() {
        let _ = crate::inputd::send_command_oneshot(&crate::inputd::InputdCommand::InjectRemote { state: None });
    }
    drop(uhid);
    atvv.stop_and_join();
    let _ = fs::remove_file(sock_path);
    Ok(())
}

#[cfg(target_os = "linux")]
fn atvv_macs_snapshot(atvv: &AtvvHandle) -> Result<HashSet<String>, ()> {
    // Only need a snapshot from known registered ATVV devices via handle; exposed cleanly:
    // Use `atvv_macs_copy` helper on AtvvHandle!
    Ok(atvv.snapshot_macs())
}

#[cfg(target_os = "linux")]
#[allow(clippy::too_many_arguments)]
fn handle_ipc_cmd(
    client_id: u64,
    cmd: DaemonCommand,
    device_dir: &Path,
    router: &mut KeyRouter,
    ownership: &mut ClientOwnership,
    atvv: &AtvvHandle,
    nodes: &mut HashMap<PathBuf, OpenEvdev>,
    next_node_id: &mut u64,
    discovered_remotes: &HashSet<String>,
    uhid: &mut UhidLifecycle<UhidGamepad>,
    power: &mut PowerLease,
    emit: &Arc<dyn Fn(DaemonEvent) + Send + Sync>,
    external_screen_off: bool,
) {
    match cmd {
        DaemonCommand::Reload => {
            let new_cfg = RemoteConfig::load(device_dir);
            let eff = router.set_config(new_cfg.clone());
            apply_effects(eff, uhid, power, router, atvv, emit, external_screen_off);
            atvv.send(AtvvCmd::ConfigChanged(new_cfg));
            // Rescan all /dev/input/event* so newly enabled/disabled devices grab/release immediately
            for (_, old) in nodes.drain() {
                let eff = router.remove_node(old.id);
                apply_effects(eff, uhid, power, router, atvv, emit, external_screen_off);
            }
            let eff = scan_input_nodes(nodes, next_node_id, router, discovered_remotes, false);
            apply_effects(eff, uhid, power, router, atvv, emit, external_screen_off);
            sync_uhid(uhid, nodes, router);
        }
        DaemonCommand::SetSwapAb { swap_ab } => {
            let eff = router.set_swap_ab(swap_ab);
            apply_effects(eff, uhid, power, router, atvv, emit, external_screen_off);
        }
        DaemonCommand::SetTextMode { active, session_id } => {
            ownership.set_text_mode(client_id, active);
            atvv.send(AtvvCmd::SetTextMode { active, session_id });
        }
        DaemonCommand::CaptureStart { mac } => {
            router.capture_mac = Some(canonical_mac(&mac));
            ownership.set_capture(client_id);
        }
        DaemonCommand::CaptureStop => {
            router.capture_mac = None;
            ownership.clear_capture();
        }
    }
}

#[cfg(target_os = "linux")]
#[allow(clippy::too_many_arguments)]
fn apply_effects(
    effects: Vec<RouterEffect>,
    uhid: &mut UhidLifecycle<UhidGamepad>,
    power: &mut PowerLease,
    router: &mut KeyRouter,
    atvv: &AtvvHandle,
    emit: &Arc<dyn Fn(DaemonEvent) + Send + Sync>,
    external_screen_off: bool,
) {
    for eff in effects {
        match eff {
            RouterEffect::UpdateUhid(held) => {
                if Path::new(crate::inputd::SOCKET_PATH).exists()
                    && crate::inputd::send_command_oneshot(&crate::inputd::InputdCommand::InjectRemote {
                        state: Some(remote_buttons_to_inputd(&held)),
                    })
                {
                    // Handled via gizlet-inputd slot 0 injection.
                } else if let Some(pad) = uhid.as_mut() {
                    let _ = pad.send_report(&held);
                }
            }
            RouterEffect::VolumeCmd(cmd) => send_volume_cmd(cmd),
            RouterEffect::PowerKey(action) => {
                // If gizlet-power already blanked the screen (e.g. background playback
                // or another app's lease) and we do not hold our own screen-off lease,
                // wake the screen instead of stacking a second `screen off` lease.
                if action == PowerKeyAction::ScreenToggle && !power.screen_off && external_screen_off {
                    let _ = power.request_screen_on(Path::new(POWER_SOCK_PATH));
                    continue;
                }
                let blanked = power.handle_power_key(action);
                if action == PowerKeyAction::ScreenToggle {
                    router.screen_off = blanked;
                    atvv.send(AtvvCmd::SetScreenOff(blanked || external_screen_off));
                    if blanked {
                        let clear_eff = router.clear_all();
                        apply_effects(clear_eff, uhid, power, router, atvv, emit, external_screen_off);
                    }
                }
            }
            RouterEffect::VoiceStart(mac) => atvv.send(AtvvCmd::KeyVoicePress { mac }),
            RouterEffect::VoiceStop(mac) => atvv.send(AtvvCmd::KeyVoiceRelease { mac }),
            RouterEffect::LearnedKey { mac, code, name, scan } => {
                emit(DaemonEvent::Key { mac, code, name, scan });
            }
        }
    }
}

#[cfg(target_os = "linux")]
struct OpenEvdev {
    id: u64,
    role: NodeRole,
    caps: EvdevCaps,
    file: fs::File,
}

#[cfg(target_os = "linux")]
struct InotifyInput {
    fd: std::os::fd::OwnedFd,
}

#[cfg(target_os = "linux")]
impl InotifyInput {
    fn open() -> std::io::Result<Self> {
        use std::ffi::CString;
        use std::os::fd::FromRawFd;
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let owned = unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) };
        let path = CString::new("/dev/input").unwrap();
        let wd = unsafe {
            libc::inotify_add_watch(
                fd,
                path.as_ptr(),
                libc::IN_CREATE | libc::IN_ATTRIB | libc::IN_DELETE,
            )
        };
        if wd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self { fd: owned })
    }

    fn drain(&mut self) {
        use std::os::fd::AsRawFd;
        let mut buf = [0u8; 1024];
        loop {
            let n = unsafe { libc::read(self.fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
            if n <= 0 {
                break;
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn set_evdev_grab(fd: std::os::fd::RawFd, grab: bool) -> bool {
    const EVIOCGRAB: libc::c_ulong = 0x4004_4590;
    let arg: libc::c_int = if grab { 1 } else { 0 };
    unsafe { libc::ioctl(fd, EVIOCGRAB as _, arg) >= 0 }
}

#[cfg(target_os = "linux")]
fn scan_input_nodes(
    nodes: &mut HashMap<PathBuf, OpenEvdev>,
    next_node_id: &mut u64,
    router: &mut KeyRouter,
    discovered_remotes: &HashSet<String>,
    _initial: bool,
) -> Vec<RouterEffect> {
    use std::os::fd::AsRawFd;

    let mut effects = Vec::new();
    let Ok(entries) = fs::read_dir("/dev/input") else {
        return effects;
    };
    let mut seen = HashSet::new();
    for entry in entries.flatten() {
        let fname = entry.file_name();
        let Some(s) = fname.to_str() else { continue };
        if !s.starts_with("event") {
            continue;
        }
        let path = entry.path();
        seen.insert(path.clone());
        if let Some(existing) = nodes.get(&path) {
            let (updated_role, eff) = reconcile_open_node(
                existing.id,
                existing.role,
                &existing.caps,
                router,
                discovered_remotes,
                |grab| {
                    let ok = set_evdev_grab(existing.file.as_raw_fd(), grab);
                    if !ok && grab {
                        eprintln!("gizlet-bt-remote: failed to EVIOCGRAB {}", path.display());
                    }
                    ok
                },
            );
            effects.extend(eff);
            match updated_role {
                Some(new_role) => {
                    if let Some(mut_node) = nodes.get_mut(&path) {
                        mut_node.role = new_role;
                    }
                }
                None => {
                    nodes.remove(&path);
                }
            }
            continue;
        }
        if let Some((caps, file)) = probe_evdev_node(&path) {
            let role = classify_evdev_node(&caps, &router.cfg, discovered_remotes);
            if role == NodeRole::Ignore {
                continue;
            }
            if role == NodeRole::RemoteGrab && !set_evdev_grab(file.as_raw_fd(), true) {
                eprintln!("gizlet-bt-remote: failed to EVIOCGRAB {}", path.display());
                continue;
            }
            let id = *next_node_id;
            *next_node_id += 1;
            router.register_node(id, &caps.uniq);
            nodes.insert(path, OpenEvdev { id, role, caps, file });
        }
    }
    // Prune vanished files and emit release effects for held keys/voice.
    let vanished: Vec<PathBuf> = nodes.keys().filter(|p| !seen.contains(*p)).cloned().collect();
    for p in vanished {
        if let Some(old) = nodes.remove(&p) {
            effects.extend(router.remove_node(old.id));
        }
    }
    effects
}

#[cfg(target_os = "linux")]
fn eviocg_bit(ev_type: u32, len: usize) -> libc::c_ulong {
    let dir = 2u32;
    ((dir << 30) | ((len as u32) << 16) | (u32::from(b'E') << 8) | (0x20 + ev_type)) as libc::c_ulong
}

#[cfg(target_os = "linux")]
fn probe_evdev_node(path: &Path) -> Option<(EvdevCaps, fs::File)> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;

    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
        .ok()?;
    let fd = file.as_raw_fd();

    let mut id: [u16; 4] = [0; 4]; // bustype, vendor, product, version
    const EVIOCGID: libc::c_ulong = 0x8008_4502;
    if unsafe { libc::ioctl(fd, EVIOCGID as _, id.as_mut_ptr()) } < 0 {
        return None;
    }
    if id[0] != BUS_BLUETOOTH {
        return None;
    }

    let mut uniq_buf = [0u8; 64];
    const EVIOCGUNIQ_64: libc::c_ulong = 0x8040_4508;
    let uniq_len = unsafe { libc::ioctl(fd, EVIOCGUNIQ_64 as _, uniq_buf.as_mut_ptr()) };
    let uniq = if uniq_len > 0 {
        let raw = String::from_utf8_lossy(&uniq_buf[..(uniq_len as usize).min(uniq_buf.len())]);
        raw.trim_end_matches('\0').trim().to_ascii_uppercase()
    } else {
        String::new()
    };

    let mut name_buf = [0u8; 128];
    const EVIOCGNAME_128: libc::c_ulong = 0x8080_4506;
    let nlen = unsafe { libc::ioctl(fd, EVIOCGNAME_128 as _, name_buf.as_mut_ptr()) };
    let name = if nlen > 0 {
        String::from_utf8_lossy(&name_buf[..(nlen as usize).min(name_buf.len())])
            .trim_end_matches('\0')
            .to_string()
    } else {
        String::new()
    };

    let mut rel_bits = [0u8; 8];
    let _ = unsafe { libc::ioctl(fd, eviocg_bit(EV_REL as u32, rel_bits.len()) as _, rel_bits.as_mut_ptr()) };
    let has_rel_xy = has_bit(&rel_bits, REL_X) || has_bit(&rel_bits, REL_Y);

    let mut key_bits = [0u8; 96]; // 768 keys covers KEY_ASSISTANT(583)
    let _ = unsafe { libc::ioctl(fd, eviocg_bit(EV_KEY as u32, key_bits.len()) as _, key_bits.as_mut_ptr()) };
    let has_key_a = has_bit(&key_bits, KEY_A);
    let has_gamepad_btn = (0x130..=0x13e).any(|b| has_bit(&key_bits, b))
        || (544..=547).any(|b| has_bit(&key_bits, b));
    let has_volume_keys =
        has_bit(&key_bits, KEY_VOLUMEUP) || has_bit(&key_bits, KEY_VOLUMEDOWN) || has_bit(&key_bits, KEY_MUTE);

    Some((
        EvdevCaps {
            bus: id[0],
            uniq,
            name,
            has_rel_xy,
            has_key_a,
            has_gamepad_btn,
            has_volume_keys,
        },
        file,
    ))
}

#[cfg(target_os = "linux")]
fn has_bit(bits: &[u8], code: u16) -> bool {
    let idx = code as usize;
    bits.get(idx / 8).is_some_and(|b| (b & (1 << (idx % 8))) != 0)
}

#[cfg(target_os = "linux")]
fn refresh_bluez_remote_macs(atvv: &AtvvHandle) -> HashSet<String> {
    let mut macs = query_bluez_remote_macs();
    if let Ok(atvv_macs) = atvv_macs_snapshot(atvv) {
        macs.extend(atvv_macs);
    }
    macs
}

#[cfg(target_os = "linux")]
fn query_bluez_remote_macs() -> HashSet<String> {
    use gizlet_base::dbus::{Connection, Value};
    let mut macs = HashSet::new();
    let Ok(mut conn) = Connection::connect_system(false) else {
        return macs;
    };
    let Ok(reply) = conn.call(
        "org.bluez",
        "/",
        "org.freedesktop.DBus.ObjectManager",
        "GetManagedObjects",
        Vec::new(),
    ) else {
        return macs;
    };
    let Some(objects) = reply.body.first().and_then(Value::as_dict_entries) else {
        return macs;
    };
    for (_, ifaces) in objects {
        let Some(dev) = ifaces.dict_get("org.bluez.Device1") else {
            continue;
        };
        let Some(addr) = dev.dict_get("Address").and_then(Value::as_str) else {
            continue;
        };
        let appearance = dev.dict_get("Appearance").and_then(Value::as_u16);
        let has_atvv = dev
            .dict_get("UUIDs")
            .and_then(|u| match u.unwrap_variant() {
                Value::Array(_, items) => Some(
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .any(|s| s.to_ascii_lowercase().contains("ab5e0001")),
                ),
                _ => None,
            })
            .unwrap_or(false);
        if has_atvv || matches!(appearance, Some(0x0180..=0x01bf)) {
            macs.insert(canonical_mac(addr));
        }
    }
    macs
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bt_remote::keymap::{KEY_A, KEY_BACK, KEY_MENU, KEY_SELECT};

    fn caps(uniq: &str, has_rel_xy: bool, has_gamepad_btn: bool, has_volume_keys: bool) -> EvdevCaps {
        EvdevCaps {
            bus: BUS_BLUETOOTH,
            uniq: uniq.into(),
            name: "Dev".into(),
            has_rel_xy,
            has_key_a: !has_gamepad_btn,
            has_gamepad_btn,
            has_volume_keys,
        }
    }

    #[test]
    fn never_grabs_mouse_or_gamepad_or_disabled_remote() {
        let mut cfg = RemoteConfig::default();
        let remote_mac = "66:77:88:99:AA:BB";
        cfg.get_or_insert_mut(remote_mac, "Remote").enabled = true;
        let discovered = HashSet::from([remote_mac.to_string()]);

        // Consumer/keyboard nodes of enabled remote -> grabbed
        assert_eq!(
            classify_evdev_node(&caps(remote_mac, false, false, true), &cfg, &discovered),
            NodeRole::RemoteGrab
        );
        // Relative pointer axis node even on same remote (air mouse) -> NEVER grabbed!
        assert_eq!(
            classify_evdev_node(&caps(remote_mac, true, false, false), &cfg, &discovered),
            NodeRole::Ignore
        );
        // Plain BLE keyboard -> passive volume bypass, NEVER grabbed
        assert_eq!(
            classify_evdev_node(&caps("22:33:44:55:66:77", false, false, true), &cfg, &discovered),
            NodeRole::KeyboardVolumePassThrough
        );
        // Plain BLE gamepad -> Ignore (handled by device-input directly)
        assert_eq!(
            classify_evdev_node(&caps("AA:BB:CC:DD:EE:FF", false, true, false), &cfg, &discovered),
            NodeRole::Ignore
        );
        // Disabled remote -> Ignore
        cfg.get_or_insert_mut(remote_mac, "Remote").enabled = false;
        assert_eq!(
            classify_evdev_node(&caps(remote_mac, false, false, true), &cfg, &discovered),
            NodeRole::Ignore
        );
    }

    #[test]
    fn merges_multi_node_mac_and_clears_zero_on_disconnect() {
        let mut cfg = RemoteConfig::default();
        let mac = "66:77:88:99:AA:BB";
        cfg.get_or_insert_mut(mac, "Mi Remote");

        let mut router = KeyRouter::new(cfg, false);
        router.register_node(1, mac); // Keyboard node (D-Pad / OK)
        router.register_node(2, mac); // Consumer Control node (Back / Home)

        // Press OK on node 1 -> East (since swap_ab == false)
        assert_eq!(
            router.handle_event(1, NodeRole::RemoteGrab, EV_KEY, KEY_SELECT, 1),
            vec![RouterEffect::UpdateUhid(BTreeSet::from([PhysicalButton::East]))]
        );
        // Press Back on node 2 while OK still held -> merges East + South
        assert_eq!(
            router.handle_event(2, NodeRole::RemoteGrab, EV_KEY, KEY_BACK, 1),
            vec![RouterEffect::UpdateUhid(BTreeSet::from([
                PhysicalButton::East,
                PhysicalButton::South
            ]))]
        );
        // Disconnect node 2 -> releases South, keeps East
        assert_eq!(
            router.remove_node(2),
            vec![RouterEffect::UpdateUhid(BTreeSet::from([PhysicalButton::East]))]
        );
        // Disconnect node 1 -> writes all-zero release
        assert_eq!(
            router.remove_node(1),
            vec![RouterEffect::UpdateUhid(BTreeSet::new())]
        );
    }

    #[test]
    fn screen_off_swallows_non_power_and_power_toggles_cleanly() {
        let mut cfg = RemoteConfig::default();
        let mac = "66:77:88:99:AA:BB";
        cfg.get_or_insert_mut(mac, "Mi Remote");
        let mut router = KeyRouter::new(cfg, false);
        router.register_node(1, mac);

        // Power press emits PowerKey effect
        assert_eq!(
            router.handle_event(1, NodeRole::RemoteGrab, EV_KEY, KEY_POWER, 1),
            vec![RouterEffect::PowerKey(PowerKeyAction::ScreenToggle)]
        );
        // When screen_off = true, OK / Search / Vol+ are all swallowed (anti-mistouch)
        router.screen_off = true;
        assert!(router.handle_event(1, NodeRole::RemoteGrab, EV_KEY, KEY_SELECT, 1).is_empty());
        assert!(router.handle_event(1, NodeRole::RemoteGrab, EV_KEY, KEY_VOLUMEUP, 1).is_empty());
        // Second power press STILL emits PowerKey so user can wake the screen!
        assert_eq!(
            router.handle_event(1, NodeRole::RemoteGrab, EV_KEY, KEY_POWER, 1),
            vec![RouterEffect::PowerKey(PowerKeyAction::ScreenToggle)]
        );
    }

    #[test]
    fn key_learning_captures_scan_and_code_and_keyboard_volume_bypasses() {
        let mut cfg = RemoteConfig::default();
        let mac = "66:77:88:99:AA:BB";
        cfg.get_or_insert_mut(mac, "Mi Remote");
        let mut router = KeyRouter::new(cfg, true);
        router.register_node(1, mac);
        router.capture_mac = Some(mac.into());

        assert!(router.handle_event(1, NodeRole::RemoteGrab, EV_MSC, MSC_SCAN, 0x0c_0040).is_empty());
        assert_eq!(
            router.handle_event(1, NodeRole::RemoteGrab, EV_KEY, KEY_MENU, 1),
            vec![RouterEffect::LearnedKey {
                mac: mac.into(),
                code: KEY_MENU,
                name: "KEY_MENU".into(),
                scan: Some("c0040".into()),
            }]
        );

        // Passive BLE keyboard volume bypass emits VolumeCmd on press & repeat, ignores KeyA
        assert_eq!(
            router.handle_event(2, NodeRole::KeyboardVolumePassThrough, EV_KEY, KEY_VOLUMEUP, 1),
            vec![RouterEffect::VolumeCmd(b'U')]
        );
        assert_eq!(
            router.handle_event(2, NodeRole::KeyboardVolumePassThrough, EV_KEY, KEY_VOLUMEUP, 2),
            vec![RouterEffect::VolumeCmd(b'U')]
        );
        assert!(router.handle_event(2, NodeRole::KeyboardVolumePassThrough, EV_KEY, KEY_A, 1).is_empty());
    }

    #[test]
    fn learned_scan_override_honored_on_repeat_and_voice_release() {
        let mut cfg = RemoteConfig::default();
        let mac = "66:77:88:99:AA:BB";
        {
            let dev = cfg.get_or_insert_mut(mac, "Mi Remote");
            // Map VolumeUp (with scan 0x0c00e9) -> Gamepad(Start)
            dev.overrides
                .insert("scan:c00e9".into(), RemoteTarget::Gamepad(crate::bt_remote::config::GamepadButton::Start));
            // Map KEY_MENU (with scan 0x0c0040) -> ActionVoice
            dev.overrides
                .insert("scan:c0040".into(), RemoteTarget::ActionVoice);
        }
        let mut router = KeyRouter::new(cfg, false);
        router.register_node(1, mac);
        router.set_atvv_macs(HashSet::from([mac.into()]));

        // Press VolumeUp with learned scan -> Gamepad(Start)
        assert!(router.handle_event(1, NodeRole::RemoteGrab, EV_MSC, MSC_SCAN, 0x0c_00e9).is_empty());
        assert_eq!(
            router.handle_event(1, NodeRole::RemoteGrab, EV_KEY, KEY_VOLUMEUP, 1),
            vec![RouterEffect::UpdateUhid(BTreeSet::from([PhysicalButton::Start]))]
        );
        // Holding VolumeUp (repeat value=2) must NOT fall back to system volume!
        assert!(router.handle_event(1, NodeRole::RemoteGrab, EV_KEY, KEY_VOLUMEUP, 2).is_empty());
        // Release VolumeUp -> releases Start
        assert_eq!(
            router.handle_event(1, NodeRole::RemoteGrab, EV_KEY, KEY_VOLUMEUP, 0),
            vec![RouterEffect::UpdateUhid(BTreeSet::new())]
        );

        // Press KEY_MENU with learned scan -> ActionVoice starts, repeat stays silent, release stops voice
        assert!(router.handle_event(1, NodeRole::RemoteGrab, EV_MSC, MSC_SCAN, 0x0c_0040).is_empty());
        assert_eq!(
            router.handle_event(1, NodeRole::RemoteGrab, EV_KEY, KEY_MENU, 1),
            vec![RouterEffect::VoiceStart(mac.into())]
        );
        assert!(router.handle_event(1, NodeRole::RemoteGrab, EV_KEY, KEY_MENU, 2).is_empty());
        assert_eq!(
            router.handle_event(1, NodeRole::RemoteGrab, EV_KEY, KEY_MENU, 0),
            vec![RouterEffect::VoiceStop(mac.into())]
        );

        // Plain un-remapped VolumeDown repeats smoothly as VolumeCmd
        assert_eq!(
            router.handle_event(1, NodeRole::RemoteGrab, EV_KEY, KEY_VOLUMEDOWN, 1),
            vec![RouterEffect::VolumeCmd(b'D')]
        );
        assert_eq!(
            router.handle_event(1, NodeRole::RemoteGrab, EV_KEY, KEY_VOLUMEDOWN, 2),
            vec![RouterEffect::VolumeCmd(b'D')]
        );

        // Mute fires on press ONLY and NEVER repeats on value==2 (both grabbed remote & passive keyboard)
        assert_eq!(
            router.handle_event(1, NodeRole::RemoteGrab, EV_KEY, KEY_MUTE, 1),
            vec![RouterEffect::VolumeCmd(b'M')]
        );
        assert!(router.handle_event(1, NodeRole::RemoteGrab, EV_KEY, KEY_MUTE, 2).is_empty());
        assert_eq!(
            router.handle_event(2, NodeRole::KeyboardVolumePassThrough, EV_KEY, KEY_MUTE, 1),
            vec![RouterEffect::VolumeCmd(b'M')]
        );
        assert!(router
            .handle_event(2, NodeRole::KeyboardVolumePassThrough, EV_KEY, KEY_MUTE, 2)
            .is_empty());
    }

    #[test]
    fn client_ownership_and_ipc_hub_cleanup_on_disconnect() {
        let mut own = ClientOwnership::default();
        own.set_capture(1);
        own.set_text_mode(1, true);
        // Unrelated client disconnecting must NOT clear client 1's capture or text mode.
        assert_eq!(own.release_client(2), (false, false));
        assert_eq!(own.release_client(1), (true, true));
        assert_eq!(own.release_client(1), (false, false));
        own.set_capture(3);
        own.clear_capture();
        assert_eq!(own.release_client(3), (false, false));

        let hub = IpcHub::new();
        let (s1, mut r1) = UnixStream::pair().unwrap();
        let (s2, mut r2) = UnixStream::pair().unwrap();
        hub.insert(1, s1);
        hub.insert(2, s2);
        assert_eq!(hub.clients.lock().unwrap().len(), 2);
        hub.remove(1);
        assert_eq!(hub.clients.lock().unwrap().len(), 1);
        hub.broadcast(&DaemonEvent::VoiceState {
            state: "idle".into(),
            level: 0.0,
        });
        // Client 1's stream was dropped on remove -> EOF (0 bytes, no leak); client 2 received the event.
        let _ = r1.set_nonblocking(true);
        let _ = r2.set_nonblocking(true);
        let mut buf = [0u8; 64];
        assert!(matches!(std::io::Read::read(&mut r1, &mut buf), Ok(0)));
        assert!(matches!(std::io::Read::read(&mut r2, &mut buf), Ok(n) if n > 0));
        hub.remove(2);
        assert!(hub.clients.lock().unwrap().is_empty());
    }

    #[test]
    fn reconciles_existing_node_when_remote_discovered_later() {
        let mac = "66:77:88:99:AA:BB";
        let node_caps = caps(mac, false, false, true);
        let mut cfg = RemoteConfig::default();
        let mut router = KeyRouter::new(cfg.clone(), false);
        let mut discovered = HashSet::new();

        // Initially BlueZ hasn't exposed ATVV UUID / remote Appearance yet:
        // node is tracked ungrabbed as KeyboardVolumePassThrough.
        let initial_role = classify_evdev_node(&node_caps, &router.cfg, &discovered);
        assert_eq!(initial_role, NodeRole::KeyboardVolumePassThrough);
        router.register_node(7, &node_caps.uniq);
        assert!(router
            .handle_event(7, initial_role, EV_KEY, KEY_SELECT, 1)
            .is_empty());

        // Later discovery exposes the remote MAC -> node must upgrade to RemoteGrab, grab EVIOCGRAB,
        // and immediately route navigation keys to the virtual gamepad.
        discovered.insert(mac.into());
        let mut grabs = Vec::new();
        let (role, eff) = reconcile_open_node(7, initial_role, &node_caps, &mut router, &discovered, |g| {
            grabs.push(g);
            true
        });
        assert_eq!(role, Some(NodeRole::RemoteGrab));
        assert_eq!(grabs, vec![true]);
        assert!(eff.is_empty());
        assert_eq!(
            router.handle_event(7, role.unwrap(), EV_KEY, KEY_SELECT, 1),
            vec![RouterEffect::UpdateUhid(BTreeSet::from([PhysicalButton::East]))]
        );

        // If discovery drops before config exists while holding a button -> downgrades & releases UHID.
        discovered.remove(mac);
        let (role_down, eff_down) =
            reconcile_open_node(7, role.unwrap(), &node_caps, &mut router, &discovered, |g| {
                grabs.push(g);
                true
            });
        assert_eq!(role_down, Some(NodeRole::KeyboardVolumePassThrough));
        assert_eq!(grabs, vec![true, false]);
        assert_eq!(eff_down, vec![RouterEffect::UpdateUhid(BTreeSet::new())]);

        // Re-discovered -> upgrades back to RemoteGrab; disabling in config drops it cleanly.
        discovered.insert(mac.into());
        let (role_up, _) =
            reconcile_open_node(7, role_down.unwrap(), &node_caps, &mut router, &discovered, |g| {
                grabs.push(g);
                true
            });
        assert_eq!(role_up, Some(NodeRole::RemoteGrab));
        assert_eq!(
            router.handle_event(7, role_up.unwrap(), EV_KEY, KEY_SELECT, 1),
            vec![RouterEffect::UpdateUhid(BTreeSet::from([PhysicalButton::East]))]
        );
        cfg.get_or_insert_mut(mac, "Remote").enabled = false;
        assert_eq!(
            router.set_config(cfg),
            vec![RouterEffect::UpdateUhid(BTreeSet::new())]
        );
        let (role2, eff2) = reconcile_open_node(7, role_up.unwrap(), &node_caps, &mut router, &discovered, |g| {
            grabs.push(g);
            true
        });
        assert_eq!(role2, None);
        assert_eq!(grabs, vec![true, false, true, false]);
        assert!(eff2.is_empty());
    }

    #[test]
    fn finds_active_udev_volume_keys_service_unit() {
        let out = "\
  gizlet-bt-remote.service loaded active running Gizlet Bluetooth remote\n\
  gizlet-volume-keys@event1.service loaded active running Adjust system volume from event1\n";
        assert_eq!(
            find_active_volume_service_from_units(out).as_deref(),
            Some("gizlet-volume-keys@event1.service")
        );
        assert_eq!(
            find_active_volume_service_from_units("  gizlet-bt-remote.service loaded active running\n"),
            None
        );
    }

    #[test]
    fn nonblocking_volume_send_drops_cleanly_when_queue_full_or_missing() {
        let dir = std::env::temp_dir().join(format!("gizlet-vol-nonblock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sock_path = dir.join("vol.sock");

        // No listener bound -> reports NoListener immediately.
        let sender = std::os::unix::net::UnixDatagram::unbound().unwrap();
        sender.set_nonblocking(true).unwrap();
        assert_eq!(
            classify_volume_send(sender.send_to(b"U", &sock_path)),
            VolumeSendStatus::NoListener
        );

        // Bind a receiver without draining -> fills queue quickly and returns QueueFull nonblockingly.
        let _receiver = std::os::unix::net::UnixDatagram::bind(&sock_path).unwrap();
        let mut saw_sent = false;
        let mut saw_full = false;
        let payload = [b'U'; 1024];
        for _ in 0..4096 {
            match classify_volume_send(sender.send_to(&payload, &sock_path)) {
                VolumeSendStatus::Sent => saw_sent = true,
                VolumeSendStatus::QueueFull => {
                    saw_full = true;
                    break;
                }
                VolumeSendStatus::NoListener => break,
            }
        }
        assert!(saw_sent);
        assert!(saw_full, "nonblocking datagram must yield QueueFull instead of blocking");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn uhid_lifecycle_creates_only_for_grabbed_remotes_and_destroys_when_idle() {
        use std::cell::Cell;
        use std::rc::Rc;

        struct FakePad {
            id: usize,
            replayed: Vec<BTreeSet<PhysicalButton>>,
            drops: Rc<Cell<usize>>,
        }

        impl Drop for FakePad {
            fn drop(&mut self) {
                self.drops.set(self.drops.get() + 1);
            }
        }

        let drops = Rc::new(Cell::new(0));
        let mut created = 0usize;
        let mut uhid = UhidLifecycle::<FakePad>::default();
        let empty = BTreeSet::new;
        let record_replay = |pad: &mut FakePad, buttons: &BTreeSet<PhysicalButton>| {
            pad.replayed.push(buttons.clone());
        };

        // Idle Bluetooth adapter (no nodes) or passive BLE keyboard volume node -> no UHID device.
        assert!(!has_remote_grab([]));
        assert!(!has_remote_grab([NodeRole::Ignore, NodeRole::KeyboardVolumePassThrough]));
        assert!(uhid
            .sync(
                has_remote_grab([NodeRole::KeyboardVolumePassThrough]),
                || -> Result<FakePad, &str> {
                    created += 1;
                    Ok(FakePad { id: created, replayed: Vec::new(), drops: Rc::clone(&drops) })
                },
                empty,
                record_replay,
            )
            .is_none());
        assert!(uhid.as_mut().is_none());
        assert_eq!(created, 0);
        assert_eq!(drops.get(), 0);

        // First grabbed remote creates exactly one UHID device and skips replay when idle.
        assert!(has_remote_grab([NodeRole::KeyboardVolumePassThrough, NodeRole::RemoteGrab]));
        assert!(uhid
            .sync(
                has_remote_grab([NodeRole::RemoteGrab]),
                || -> Result<FakePad, &str> {
                    created += 1;
                    Ok(FakePad { id: created, replayed: Vec::new(), drops: Rc::clone(&drops) })
                },
                empty,
                record_replay,
            )
            .is_none());
        assert_eq!(uhid.as_mut().map(|p| p.id), Some(1));
        assert!(uhid.as_mut().unwrap().replayed.is_empty());
        assert_eq!(created, 1);

        // Second node on same/another remote or Reload keeping a remote reuses the same UHID device.
        assert!(uhid
            .sync(
                has_remote_grab([NodeRole::RemoteGrab, NodeRole::RemoteGrab]),
                || -> Result<FakePad, &str> {
                    created += 1;
                    Ok(FakePad { id: created, replayed: Vec::new(), drops: Rc::clone(&drops) })
                },
                empty,
                record_replay,
            )
            .is_none());
        assert_eq!(uhid.as_mut().map(|p| p.id), Some(1));
        assert_eq!(created, 1);
        assert_eq!(drops.get(), 0);

        // Last grabbed remote disconnects (even if a BLE keyboard remains) -> drops UHID device.
        assert!(uhid
            .sync(
                has_remote_grab([NodeRole::KeyboardVolumePassThrough]),
                || -> Result<FakePad, &str> {
                    created += 1;
                    Ok(FakePad { id: created, replayed: Vec::new(), drops: Rc::clone(&drops) })
                },
                empty,
                record_replay,
            )
            .is_none());
        assert!(uhid.as_mut().is_none());
        assert_eq!(drops.get(), 1);

        // Transient /dev/uhid error logs once per streak; buttons held in KeyRouter during the
        // outage are replayed immediately once /dev/uhid creation recovers.
        let mut cfg = RemoteConfig::default();
        let mac = "66:77:88:99:AA:BB";
        cfg.get_or_insert_mut(mac, "Mi Remote");
        let mut router = KeyRouter::new(cfg, false);
        router.register_node(1, mac);

        assert_eq!(
            uhid.sync(true, || -> Result<FakePad, &str> { Err("no /dev/uhid") }, || router.aggregate_buttons(), record_replay),
            Some("no /dev/uhid")
        );
        assert_eq!(
            uhid.sync(true, || -> Result<FakePad, &str> { Err("no /dev/uhid") }, || router.aggregate_buttons(), record_replay),
            None,
            "repeated failure in same streak should not spam logs"
        );
        // Press and hold OK while /dev/uhid is still unavailable -> latched in router.
        assert_eq!(
            router.handle_event(1, NodeRole::RemoteGrab, EV_KEY, KEY_SELECT, 1),
            vec![RouterEffect::UpdateUhid(BTreeSet::from([PhysicalButton::East]))]
        );
        // When /dev/uhid recovers on the next sync, the latched button is replayed at creation.
        assert!(uhid
            .sync(
                true,
                || -> Result<FakePad, &str> {
                    created += 1;
                    Ok(FakePad { id: created, replayed: Vec::new(), drops: Rc::clone(&drops) })
                },
                || router.aggregate_buttons(),
                record_replay,
            )
            .is_none());
        let recovered = uhid.as_mut().expect("recovered UHID pad");
        assert_eq!(recovered.id, 2);
        assert_eq!(recovered.replayed, vec![BTreeSet::from([PhysicalButton::East])]);

        // Dropping back to idle resets the warning latch so a future outage logs again.
        assert!(uhid.sync(false, || -> Result<FakePad, &str> { unreachable!() }, empty, record_replay).is_none());
        assert_eq!(drops.get(), 2);
        assert_eq!(
            uhid.sync(true, || -> Result<FakePad, &str> { Err("unavailable again") }, empty, record_replay),
            Some("unavailable again")
        );
    }

    #[test]
    fn syn_dropped_releases_latched_keys_and_voice_without_unlinking_node() {
        use super::super::keymap::KEY_SEARCH;

        let mut cfg = RemoteConfig::default();
        let mac = "AA:11:22:33:44:55";
        cfg.get_or_insert_mut(mac, "ATVV Remote");
        let mut router = KeyRouter::new(cfg, false);
        router.set_atvv_macs(HashSet::from([mac.to_string()]));
        router.register_node(1, mac);

        // Hold both a gamepad button and the ATVV voice button.
        assert_eq!(
            router.handle_event(1, NodeRole::RemoteGrab, EV_KEY, KEY_SELECT, 1),
            vec![RouterEffect::UpdateUhid(BTreeSet::from([PhysicalButton::East]))]
        );
        assert_eq!(
            router.handle_event(1, NodeRole::RemoteGrab, EV_KEY, KEY_SEARCH, 1),
            vec![RouterEffect::VoiceStart(mac.to_string())]
        );

        // SYN_DROPPED releases both the latched gamepad button and the voice hold.
        let eff = router.handle_event(1, NodeRole::RemoteGrab, EV_SYN, SYN_DROPPED, 0);
        assert!(eff.contains(&RouterEffect::UpdateUhid(BTreeSet::new())));
        assert!(eff.contains(&RouterEffect::VoiceStop(mac.to_string())));
        assert!(router.aggregate_buttons().is_empty());

        // The node remains registered so subsequent key presses still route normally.
        assert_eq!(
            router.handle_event(1, NodeRole::RemoteGrab, EV_KEY, KEY_SELECT, 1),
            vec![RouterEffect::UpdateUhid(BTreeSet::from([PhysicalButton::East]))]
        );
    }

    #[test]
    fn request_screen_on_sends_oneshot_wake_without_holding_lease() {
        use std::io::Read;
        use std::os::unix::net::UnixListener;

        let dir = std::env::temp_dir().join(format!(
            "gizlet-power-wake-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("power.sock");
        let listener = UnixListener::bind(&sock).unwrap();

        let power = PowerLease::default();
        assert!(!power.screen_off);
        assert!(power.request_screen_on(&sock));
        assert!(!power.screen_off);

        let (mut server, _) = listener.accept().unwrap();
        let mut received = String::new();
        server.read_to_string(&mut received).unwrap();
        assert_eq!(received, "screen on\n");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
