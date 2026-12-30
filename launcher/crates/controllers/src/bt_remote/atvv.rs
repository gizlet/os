//! BlueZ D-Bus ATVV (`AB5E0001-5A21-4F05-BC7D-AF01F617B664`) GATT wireless microphone client.

use super::adpcm::{
    get_caps_cmd, parse_ctl_notification, rms_level, AdpcmDecoder, AtvvCaps, CtlEvent,
    TARGET_SAMPLE_RATE, ATVV_CTL_UUID, ATVV_RX_UUID, ATVV_TX_UUID,
};
use super::config::{canonical_mac, RemoteConfig, VoiceMode};
use super::dictation;
use super::pw_mic::PwMicWriter;
use super::DaemonEvent;
use gizlet_base::dbus::{Connection, MsgType, Value};
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::os::fd::OwnedFd;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, RwLock};
use std::thread;
use std::time::{Duration, Instant};

const MAX_RECORD_SECS: u64 = 30;
const MIN_DICTATION_SAMPLES: usize = 3_200; // 200 ms @ 16 kHz
const MAX_DICTATION_SAMPLES: usize = TARGET_SAMPLE_RATE as usize * 30;

#[derive(Debug)]
pub enum AtvvCmd {
    KeyVoicePress { mac: String },
    KeyVoiceRelease { mac: String },
    ConfigChanged(RemoteConfig),
    SetTextMode { active: bool, session_id: u64 },
    SetScreenOff(bool),
    Shutdown,
}

#[derive(Clone, Default)]
struct GattChars {
    mac: String,
    name: String,
    services_resolved: bool,
    tx_path: String,
    rx_path: String,
    ctl_path: String,
    caps: AtvvCaps,
    caps_queried: bool,
    ctl_notifying: bool,
    rx_notifying: bool,
    acquire_fd_failed: bool,
}

enum RxEvent {
    Audio { mac: String, data: Vec<u8> },
    AudioFdClosed { mac: String },
}

struct ActiveCapture {
    mac: String,
    started_at: Instant,
    ptt_held: bool,
    dictate: bool,
    session_id: Option<u64>,
    decoder: AdpcmDecoder,
    dictation_pcm: Vec<i16>,
    last_level_emit: Instant,
}

pub struct AtvvHandle {
    cmd_tx: mpsc::Sender<AtvvCmd>,
    atvv_macs: Arc<RwLock<HashSet<String>>>,
    join: Option<thread::JoinHandle<()>>,
}

impl AtvvHandle {
    pub fn send(&self, cmd: AtvvCmd) {
        let _ = self.cmd_tx.send(cmd);
    }

    pub fn stop_and_join(mut self) {
        let _ = self.cmd_tx.send(AtvvCmd::Shutdown);
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
    }

    pub fn has_atvv(&self, mac: &str) -> bool {
        self.atvv_macs
            .read()
            .map(|set| set.contains(&canonical_mac(mac)))
            .unwrap_or(false)
    }

    pub fn snapshot_macs(&self) -> HashSet<String> {
        self.atvv_macs
            .read()
            .map(|set| set.clone())
            .unwrap_or_default()
    }
}

pub fn spawn(
    device_dir: PathBuf,
    initial_cfg: RemoteConfig,
    emit_event: Arc<dyn Fn(DaemonEvent) + Send + Sync>,
) -> AtvvHandle {
    let (cmd_tx, cmd_rx) = mpsc::channel();
    let atvv_macs = Arc::new(RwLock::new(HashSet::new()));
    let macs_ref = Arc::clone(&atvv_macs);

    let join = thread::Builder::new()
        .name("gizlet-bt-atvv".into())
        .spawn(move || {
            run_atvv_supervisor(device_dir, initial_cfg, cmd_rx, macs_ref, emit_event);
        })
        .ok();

    AtvvHandle {
        cmd_tx,
        atvv_macs,
        join,
    }
}

fn run_atvv_supervisor(
    device_dir: PathBuf,
    mut cfg: RemoteConfig,
    cmd_rx: mpsc::Receiver<AtvvCmd>,
    atvv_macs: Arc<RwLock<HashSet<String>>>,
    emit_event: Arc<dyn Fn(DaemonEvent) + Send + Sync>,
) {
    let mut text_session: Option<u64> = None;
    let mut screen_off = false;
    let dictation_worker = DictationWorker::spawn(gizlet_base::names::BASE_URL.to_string(), Arc::clone(&emit_event));

    loop {
        if drain_control_only(&cmd_rx, &mut cfg, &mut text_session, &mut screen_off) {
            return;
        }
        if let Err(err) = run_atvv_dbus_session(
            &device_dir,
            &mut cfg,
            &mut text_session,
            &mut screen_off,
            &cmd_rx,
            &atvv_macs,
            &dictation_worker,
            &emit_event,
        ) {
            if err == SessionExit::Shutdown {
                drop(dictation_worker);
                return;
            }
            if let Ok(mut set) = atvv_macs.write() {
                set.clear();
            }
            match cmd_rx.recv_timeout(Duration::from_secs(2)) {
                Ok(AtvvCmd::Shutdown) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                    drop(dictation_worker);
                    return;
                }
                Ok(AtvvCmd::ConfigChanged(c)) => cfg = c,
                Ok(AtvvCmd::SetTextMode { active, session_id }) => {
                    text_session = active.then_some(session_id);
                }
                Ok(AtvvCmd::SetScreenOff(s)) => screen_off = s,
                Ok(AtvvCmd::KeyVoicePress { .. } | AtvvCmd::KeyVoiceRelease { .. })
                | Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        } else {
            drop(dictation_worker);
            return;
        }
    }
}

struct DictationJob {
    samples: Vec<i16>,
    session_id: Option<u64>,
}

struct DictationWorker {
    tx: mpsc::Sender<DictationJob>,
    join: Option<thread::JoinHandle<()>>,
}

impl DictationWorker {
    fn spawn(base_url: String, emit: Arc<dyn Fn(DaemonEvent) + Send + Sync>) -> Self {
        let (tx, rx) = mpsc::channel::<DictationJob>();
        let join = thread::Builder::new()
            .name("gizlet-bt-dictate".into())
            .spawn(move || run_dictation_worker(&base_url, rx, emit))
            .ok();
        Self { tx, join }
    }

    fn enqueue(&self, samples: Vec<i16>, session_id: Option<u64>) {
        let _ = self.tx.send(DictationJob { samples, session_id });
    }
}

impl Drop for DictationWorker {
    fn drop(&mut self) {
        let (dummy_tx, _) = mpsc::channel();
        let _ = std::mem::replace(&mut self.tx, dummy_tx);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn run_dictation_worker(
    base_url: &str,
    rx: mpsc::Receiver<DictationJob>,
    emit: Arc<dyn Fn(DaemonEvent) + Send + Sync>,
) {
    let mut pending: Option<DictationJob> = rx.recv().ok();
    while let Some(job) = pending {
        match dictation::transcribe_samples(base_url, &job.samples) {
            Ok(text) if !text.is_empty() => {
                emit(DaemonEvent::Dictation {
                    text,
                    session_id: job.session_id,
                });
            }
            Ok(_) => {}
            Err(err) => {
                emit(DaemonEvent::DictationError {
                    code: err.code,
                    message: err.message,
                    session_id: job.session_id,
                });
            }
        }
        pending = match rx.try_recv() {
            Ok(next) => Some(next),
            Err(_) => {
                emit(DaemonEvent::VoiceState {
                    state: "idle".into(),
                    level: 0.0,
                });
                rx.recv().ok()
            }
        };
    }
}

fn drain_control_only(
    cmd_rx: &mpsc::Receiver<AtvvCmd>,
    cfg: &mut RemoteConfig,
    text_session: &mut Option<u64>,
    screen_off: &mut bool,
) -> bool {
    while let Ok(cmd) = cmd_rx.try_recv() {
        match cmd {
            AtvvCmd::ConfigChanged(c) => *cfg = c,
            AtvvCmd::SetTextMode { active, session_id } => {
                *text_session = active.then_some(session_id);
            }
            AtvvCmd::SetScreenOff(s) => *screen_off = s,
            AtvvCmd::Shutdown => return true,
            AtvvCmd::KeyVoicePress { .. } | AtvvCmd::KeyVoiceRelease { .. } => {}
        }
    }
    false
}

#[derive(PartialEq, Eq)]
enum SessionExit {
    Reconnect,
    Shutdown,
}

fn run_atvv_dbus_session(
    _device_dir: &PathBuf,
    cfg: &mut RemoteConfig,
    text_session: &mut Option<u64>,
    screen_off: &mut bool,
    cmd_rx: &mpsc::Receiver<AtvvCmd>,
    atvv_macs: &Arc<RwLock<HashSet<String>>>,
    dictation_worker: &DictationWorker,
    emit_event: &Arc<dyn Fn(DaemonEvent) + Send + Sync>,
) -> Result<(), SessionExit> {
    let mut conn = Connection::connect_system(true).map_err(|_| SessionExit::Reconnect)?;
    for rule in [
        "type='signal',sender='org.bluez',interface='org.freedesktop.DBus.ObjectManager',member='InterfacesAdded'",
        "type='signal',sender='org.bluez',interface='org.freedesktop.DBus.ObjectManager',member='InterfacesRemoved'",
        "type='signal',sender='org.bluez',interface='org.freedesktop.DBus.Properties',member='PropertiesChanged',arg0='org.bluez.GattCharacteristic1'",
        "type='signal',sender='org.bluez',interface='org.freedesktop.DBus.Properties',member='PropertiesChanged',arg0='org.bluez.Device1'",
    ] {
        let _ = conn.add_match(rule);
    }

    let (rx_tx, rx_rx) = mpsc::channel::<RxEvent>();
    let mut devices: HashMap<String, GattChars> = HashMap::new(); // dev_path -> GattChars
    let mut path_to_role: HashMap<String, (String, &'static str)> = HashMap::new(); // char_path -> (dev_path, "rx"|"ctl")
    let mut audio_fd_stops: HashMap<String, Arc<AtomicBool>> = HashMap::new(); // mac -> stop flag
    let mut mic_writer: Option<(String, PwMicWriter)> = None;
    let mut capture: Option<ActiveCapture> = None;

    refresh_atvv_objects(
        &mut conn,
        &mut devices,
        &mut path_to_role,
        atvv_macs,
        cfg,
        &mut capture,
        &mut mic_writer,
        &rx_tx,
        &mut audio_fd_stops,
        &dictation_worker,
        emit_event,
    );

    let mut need_rescan = false;
    let mut last_rescan = Instant::now();

    loop {
        while let Ok(cmd) = cmd_rx.try_recv() {
            match cmd {
                AtvvCmd::Shutdown => {
                    for (_, stop) in audio_fd_stops.drain() {
                        stop.store(true, Ordering::Release);
                    }
                    drop(mic_writer);
                    return Err(SessionExit::Shutdown);
                }
                AtvvCmd::ConfigChanged(new_cfg) => {
                    *cfg = new_cfg;
                    need_rescan = true;
                }
                AtvvCmd::SetTextMode { active, session_id } => {
                    *text_session = active.then_some(session_id);
                }
                AtvvCmd::SetScreenOff(s) => {
                    *screen_off = s;
                    if s {
                        stop_capture(&mut conn, &devices, &mut capture, &mic_writer, dictation_worker, emit_event);
                    }
                }
                AtvvCmd::KeyVoicePress { mac } => {
                    let mac = canonical_mac(&mac);
                    if !*screen_off
                        && cfg.get(&mac).is_none_or(|d| d.enabled && d.voice_mode != VoiceMode::Key)
                    {
                        if let Some(dev_path) = devices.iter().find(|(_, d)| d.mac == mac).map(|(p, _)| p.clone()) {
                            let session = text_session
                                .filter(|_| cfg.get(&mac).is_none_or(|d| d.voice_mode == VoiceMode::AtvvDictate));
                            begin_capture_for_device(
                                &dev_path,
                                true,
                                session,
                                &devices,
                                &mut capture,
                                &mut mic_writer,
                                dictation_worker,
                                emit_event,
                                &mut |p, b| {
                                    let _ = write_char(&mut conn, p, b);
                                },
                            );
                        }
                    }
                }
                AtvvCmd::KeyVoiceRelease { mac } => {
                    let mac = canonical_mac(&mac);
                    if capture.as_ref().is_some_and(|c| c.mac == mac && c.ptt_held) {
                        stop_capture(&mut conn, &devices, &mut capture, &mic_writer, dictation_worker, emit_event);
                    }
                }
            }
        }

        while let Ok(rx) = rx_rx.try_recv() {
            match rx {
                RxEvent::Audio { mac, data } => {
                    handle_audio_chunk(&mac, &data, &mut capture, &mic_writer, emit_event);
                }
                RxEvent::AudioFdClosed { mac } => {
                    audio_fd_stops.remove(&mac);
                    if let Some(dev) = devices.values_mut().find(|d| d.mac == mac) {
                        // A suspend/resume link drop closes the notify fd with EOF;
                        // rescan BlueZ state rather than permanently disabling AcquireNotify.
                        dev.rx_notifying = false;
                        need_rescan = true;
                    }
                }
            }
        }

        if let Some(ref c) = capture {
            if c.started_at.elapsed() >= Duration::from_secs(MAX_RECORD_SECS) {
                stop_capture(&mut conn, &devices, &mut capture, &mic_writer, dictation_worker, emit_event);
            }
        }

        let retry_due = last_rescan.elapsed() >= Duration::from_secs(2)
            && has_pending_subscriptions(&devices, cfg);
        if need_rescan
            || retry_due
            || (last_rescan.elapsed() >= Duration::from_secs(8) && devices.is_empty())
        {
            need_rescan = false;
            last_rescan = Instant::now();
            refresh_atvv_objects(
                &mut conn,
                &mut devices,
                &mut path_to_role,
                atvv_macs,
                cfg,
                &mut capture,
                &mut mic_writer,
                &rx_tx,
                &mut audio_fd_stops,
                &dictation_worker,
                emit_event,
            );
        }

        match conn.try_next_message(20) {
            Ok(Some(msg)) => {
                if msg.msg_type != MsgType::Signal {
                    continue;
                }
                match msg.member.as_deref() {
                    Some("InterfacesAdded") | Some("InterfacesRemoved") => {
                        need_rescan = true;
                    }
                    Some("PropertiesChanged") => {
                        let iface = msg.body.first().and_then(Value::as_str);
                        let changed = msg.body.get(1);
                        let Some(path) = msg.path.as_deref() else { continue };
                        if iface == Some("org.bluez.Device1") {
                            if changed.and_then(|c| c.dict_get("Connected")).is_some()
                                || changed.and_then(|c| c.dict_get("ServicesResolved")).is_some()
                            {
                                need_rescan = true;
                            }
                        } else if iface == Some("org.bluez.GattCharacteristic1") {
                            if let Some(bytes) = changed.and_then(|c| c.dict_get("Value")).and_then(Value::as_bytes) {
                                if let Some((dev_path, role)) = path_to_role.get(path).cloned() {
                                    if role == "rx" {
                                        if let Some(dev) = devices.get(&dev_path) {
                                            handle_audio_chunk(&dev.mac, &bytes, &mut capture, &mic_writer, emit_event);
                                        }
                                    } else if role == "ctl" {
                                        handle_ctl_packet(
                                            &mut conn,
                                            &dev_path,
                                            &bytes,
                                            &mut devices,
                                            &mut capture,
                                            &mut mic_writer,
                                            cfg,
                                            *text_session,
                                            *screen_off,
                                            dictation_worker,
                                            emit_event,
                                        );
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(None) => {}
            Err(_) => {
                for (_, stop) in audio_fd_stops.drain() {
                    stop.store(true, Ordering::Release);
                }
                drop(mic_writer);
                return Err(SessionExit::Reconnect);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn refresh_atvv_objects(
    conn: &mut Connection,
    devices: &mut HashMap<String, GattChars>,
    path_to_role: &mut HashMap<String, (String, &'static str)>,
    atvv_macs: &Arc<RwLock<HashSet<String>>>,
    cfg: &RemoteConfig,
    capture: &mut Option<ActiveCapture>,
    mic_writer: &mut Option<(String, PwMicWriter)>,
    rx_tx: &mpsc::Sender<RxEvent>,
    audio_fd_stops: &mut HashMap<String, Arc<AtomicBool>>,
    dictation_worker: &DictationWorker,
    emit_event: &Arc<dyn Fn(DaemonEvent) + Send + Sync>,
) {
    let Ok(reply) = conn.call(
        "org.bluez",
        "/",
        "org.freedesktop.DBus.ObjectManager",
        "GetManagedObjects",
        Vec::new(),
    ) else {
        return;
    };
    let Some(objects) = reply.body.first().and_then(Value::as_dict_entries) else {
        return;
    };

    let mut conn_devs: HashMap<String, (String, String, bool)> = HashMap::new(); // dev_path -> (mac, name, services_resolved)
    for (path_val, ifaces) in &objects {
        let Some(path) = path_val.as_str() else { continue };
        if let Some(dev_props) = ifaces.dict_get("org.bluez.Device1") {
            let connected = dev_props.dict_get("Connected").and_then(Value::as_bool).unwrap_or(false);
            if connected {
                if let Some(addr) = dev_props.dict_get("Address").and_then(Value::as_str) {
                    let name = dev_props
                        .dict_get("Name")
                        .or_else(|| dev_props.dict_get("Alias"))
                        .and_then(Value::as_str)
                        .unwrap_or(addr)
                        .to_string();
                    let resolved = dev_props
                        .dict_get("ServicesResolved")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    conn_devs.insert(path.to_string(), (canonical_mac(addr), name, resolved));
                }
            }
        }
    }

    let mut found: HashMap<String, GattChars> = HashMap::new();
    for (path_val, ifaces) in &objects {
        let Some(path) = path_val.as_str() else { continue };
        let Some(ch_props) = ifaces.dict_get("org.bluez.GattCharacteristic1") else {
            continue;
        };
        let Some(uuid) = ch_props.dict_get("UUID").and_then(Value::as_str) else {
            continue;
        };
        let uuid_l = uuid.to_ascii_lowercase();
        if uuid_l != ATVV_TX_UUID && uuid_l != ATVV_RX_UUID && uuid_l != ATVV_CTL_UUID {
            continue;
        }
        let Some((dev_path, (mac, name, resolved))) =
            conn_devs.iter().find(|(dp, _)| path.starts_with(dp.as_str()))
        else {
            continue;
        };
        let entry = found.entry(dev_path.clone()).or_insert_with(|| GattChars {
            mac: mac.clone(),
            name: name.clone(),
            services_resolved: *resolved,
            ..GattChars::default()
        });
        if uuid_l == ATVV_TX_UUID {
            entry.tx_path = path.to_string();
        } else if uuid_l == ATVV_RX_UUID {
            entry.rx_path = path.to_string();
            entry.rx_notifying = ch_props.dict_get("Notifying").and_then(Value::as_bool).unwrap_or(false);
        } else if uuid_l == ATVV_CTL_UUID {
            entry.ctl_path = path.to_string();
            entry.ctl_notifying = ch_props.dict_get("Notifying").and_then(Value::as_bool).unwrap_or(false);
        }
    }

    found.retain(|_, d| !d.tx_path.is_empty() && !d.rx_path.is_empty() && !d.ctl_path.is_empty());

    // Trust BlueZ's live `Notifying` flags so a suspend/resume disconnect+reconnect cycle
    // (which reuses the same D-Bus object path) always re-subscribes GATT notifications.
    let old = std::mem::take(devices);
    for (dp, mut info) in found {
        if let Some(prev) = old.get(&dp) {
            if info.ctl_notifying && info.rx_notifying {
                info.caps = prev.caps.clone();
                info.caps_queried = prev.caps_queried;
                info.acquire_fd_failed = prev.acquire_fd_failed;
            } else {
                info.caps = prev.caps.clone();
            }
        }
        devices.insert(dp, info);
    }

    // Stop fd readers for disconnected MACs
    let active_macs: HashSet<String> = devices.values().map(|d| d.mac.clone()).collect();
    audio_fd_stops.retain(|mac, stop| {
        if active_macs.contains(mac) {
            true
        } else {
            stop.store(true, Ordering::Release);
            false
        }
    });
    if let Ok(mut set) = atvv_macs.write() {
        *set = active_macs.clone();
    }

    // Finish any CTL- or PTT-started capture whose source remote disconnected or disabled voice.
    finalize_capture_if_source_gone(devices, cfg, capture, mic_writer, dictation_worker, emit_event, &mut |p, b| {
        let _ = write_char(conn, p, b);
    });
    let active_capture_mac = capture.as_ref().map(|c| c.mac.as_str());

    path_to_role.clear();
    for (dp, dev) in devices.iter_mut() {
        path_to_role.insert(dev.rx_path.clone(), (dp.clone(), "rx"));
        path_to_role.insert(dev.ctl_path.clone(), (dp.clone(), "ctl"));

        let voice_enabled = cfg.get(&dev.mac).is_none_or(|c| c.enabled && c.voice_mode != VoiceMode::Key);
        if voice_enabled && dev.services_resolved {
            if !dev.ctl_notifying && start_notify(conn, &dev.ctl_path).is_ok() {
                dev.ctl_notifying = true;
            }
            if !dev.rx_notifying {
                if !dev.acquire_fd_failed && !audio_fd_stops.contains_key(&dev.mac) {
                    if let Ok((fd, _mtu)) = acquire_notify(conn, &dev.rx_path) {
                        let stop = Arc::new(AtomicBool::new(false));
                        audio_fd_stops.insert(dev.mac.clone(), Arc::clone(&stop));
                        spawn_fd_audio_reader(dev.mac.clone(), fd, stop, rx_tx.clone());
                        dev.rx_notifying = true;
                    } else if start_notify(conn, &dev.rx_path).is_ok() {
                        dev.acquire_fd_failed = true;
                        dev.rx_notifying = true;
                    }
                } else if audio_fd_stops.contains_key(&dev.mac) {
                    dev.rx_notifying = true;
                } else if dev.acquire_fd_failed && start_notify(conn, &dev.rx_path).is_ok() {
                    dev.rx_notifying = true;
                }
            }
            if !dev.caps_queried && write_char(conn, &dev.tx_path, &get_caps_cmd()).is_ok() {
                dev.caps_queried = true;
            }
        }
    }

    // Sync PipeWire virtual mic node (`gizlet_atvv_mic`) with connected eligible ATVV devices.
    // Keep any currently capturing remote as source, else keep current MAC if eligible.
    let active_valid = mic_writer.as_ref().is_some_and(|(cur_mac, _)| {
        active_capture_mac.is_none_or(|cap_mac| cap_mac == cur_mac)
            && devices
                .values()
                .any(|d| &d.mac == cur_mac && cfg.get(&d.mac).is_none_or(|c| c.enabled && c.voice_mode != VoiceMode::Key))
    });
    if active_valid {
        return;
    }
    let desired = active_capture_mac
        .and_then(|cap_mac| {
            devices
                .values()
                .find(|d| d.mac == cap_mac && cfg.get(&d.mac).is_none_or(|c| c.enabled && c.voice_mode != VoiceMode::Key))
        })
        .or_else(|| {
            devices
                .values()
                .filter(|d| cfg.get(&d.mac).is_none_or(|c| c.enabled && c.voice_mode != VoiceMode::Key))
                .min_by(|a, b| a.mac.cmp(&b.mac))
        });
    *mic_writer = None;
    if let Some(dev) = desired {
        *mic_writer = PwMicWriter::start(&dev.name).map(|w| (dev.mac.clone(), w));
    }
}

fn has_pending_subscriptions(devices: &HashMap<String, GattChars>, cfg: &RemoteConfig) -> bool {
    devices.values().any(|d| {
        d.services_resolved
            && cfg
                .get(&d.mac)
                .is_none_or(|c| c.enabled && c.voice_mode != VoiceMode::Key)
            && (!d.ctl_notifying || !d.rx_notifying || !d.caps_queried)
    })
}

fn acquire_notify(conn: &mut Connection, path: &str) -> Result<(OwnedFd, u16), ()> {
    let mut reply = conn
        .call(
            "org.bluez",
            path,
            "org.bluez.GattCharacteristic1",
            "AcquireNotify",
            vec![Value::dict_bytes(Vec::new())],
        )
        .map_err(|_| ())?;
    let idx = reply.body.first().and_then(Value::as_fd_index).ok_or(())?;
    let mtu = reply.body.get(1).and_then(Value::as_u16).unwrap_or(20);
    let fd = reply.take_fd(idx).map_err(|_| ())?;
    Ok((fd, mtu))
}

fn start_notify(conn: &mut Connection, path: &str) -> Result<(), ()> {
    conn.call(
        "org.bluez",
        path,
        "org.bluez.GattCharacteristic1",
        "StartNotify",
        Vec::new(),
    )
    .map(|_| ())
    .map_err(|_| ())
}

fn write_char(conn: &mut Connection, path: &str, data: &[u8]) -> Result<(), ()> {
    let opts = Value::dict_bytes(vec![("type", Value::String("request".into()))]);
    if conn
        .call(
            "org.bluez",
            path,
            "org.bluez.GattCharacteristic1",
            "WriteValue",
            vec![Value::byte_array(data), opts],
        )
        .is_ok()
    {
        return Ok(());
    }
    conn.call(
        "org.bluez",
        path,
        "org.bluez.GattCharacteristic1",
        "WriteValue",
        vec![Value::byte_array(data), Value::dict_bytes(Vec::new())],
    )
    .map(|_| ())
    .map_err(|_| ())
}

fn spawn_fd_audio_reader(
    mac: String,
    fd: OwnedFd,
    stop: Arc<AtomicBool>,
    rx_tx: mpsc::Sender<RxEvent>,
) {
    thread::Builder::new()
        .name("gizlet-atvv-rx".into())
        .spawn(move || {
            let mut file = std::fs::File::from(fd);
            let mut buf = [0u8; 512];
            while !stop.load(Ordering::Acquire) {
                match file.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if rx_tx
                            .send(RxEvent::Audio {
                                mac: mac.clone(),
                                data: buf[..n].to_vec(),
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            let _ = rx_tx.send(RxEvent::AudioFdClosed { mac });
        })
        .ok();
}

#[allow(clippy::too_many_arguments)]
fn handle_ctl_packet(
    conn: &mut Connection,
    dev_path: &str,
    data: &[u8],
    devices: &mut HashMap<String, GattChars>,
    capture: &mut Option<ActiveCapture>,
    mic_writer: &mut Option<(String, PwMicWriter)>,
    cfg: &RemoteConfig,
    text_session: Option<u64>,
    screen_off: bool,
    dictation_worker: &DictationWorker,
    emit_event: &Arc<dyn Fn(DaemonEvent) + Send + Sync>,
) {
    let Some(ev) = parse_ctl_notification(data) else {
        return;
    };
    let Some(mac) = devices.get(dev_path).map(|d| d.mac.clone()) else {
        return;
    };
    match ev {
        CtlEvent::CapsResp(caps) => {
            if let Some(dev) = devices.get_mut(dev_path) {
                dev.caps = caps;
            }
        }
        CtlEvent::StartSearch => {
            if screen_off || cfg.get(&mac).is_some_and(|c| !c.enabled || c.voice_mode == VoiceMode::Key) {
                return;
            }
            let session =
                text_session.filter(|_| cfg.get(&mac).is_none_or(|c| c.voice_mode == VoiceMode::AtvvDictate));
            if capture.as_ref().is_none_or(|c| c.mac != mac) {
                begin_capture_for_device(
                    dev_path,
                    false,
                    session,
                    devices,
                    capture,
                    mic_writer,
                    dictation_worker,
                    emit_event,
                    &mut |p, b| {
                        let _ = write_char(conn, p, b);
                    },
                );
            }
        }
        CtlEvent::AudioStart { .. } => {
            let Some(dev) = devices.get(dev_path) else {
                return;
            };
            if let Some(ref mut cap) = capture {
                if cap.mac == dev.mac {
                    cap.decoder.reset(dev.caps.frame_bytes, dev.caps.sample_rate());
                }
            }
        }
        CtlEvent::AudioStop { .. } => {
            if capture.as_ref().is_some_and(|c| c.mac == mac) {
                stop_capture(conn, devices, capture, mic_writer, dictation_worker, emit_event);
            }
        }
        CtlEvent::MicOpenError(_) | CtlEvent::Unknown(_) => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn begin_capture_for_device<F: FnMut(&str, &[u8])>(
    dev_path: &str,
    ptt_held: bool,
    session_id: Option<u64>,
    devices: &HashMap<String, GattChars>,
    capture: &mut Option<ActiveCapture>,
    mic_writer: &mut Option<(String, PwMicWriter)>,
    dictation_worker: &DictationWorker,
    emit_event: &Arc<dyn Fn(DaemonEvent) + Send + Sync>,
    write_cmd: &mut F,
) {
    let Some(target_mac) = devices.get(dev_path).map(|d| d.mac.clone()) else {
        return;
    };
    if let Some(ref mut existing) = capture {
        if existing.mac == target_mac {
            if ptt_held {
                existing.ptt_held = true;
            }
            return;
        }
        stop_capture_with(devices, capture, mic_writer, dictation_worker, emit_event, write_cmd);
    }
    let Some(dev) = devices.get(dev_path) else {
        return;
    };
    write_cmd(&dev.tx_path, &dev.caps.mic_open_cmd());
    if let Some((ref mut active_mac, _)) = mic_writer {
        if *active_mac != dev.mac {
            *active_mac = dev.mac.clone();
        }
    }
    *capture = Some(ActiveCapture {
        mac: dev.mac.clone(),
        started_at: Instant::now(),
        ptt_held,
        dictate: session_id.is_some(),
        session_id,
        decoder: AdpcmDecoder::new(dev.caps.frame_bytes, dev.caps.sample_rate()),
        dictation_pcm: Vec::new(),
        last_level_emit: Instant::now(),
    });
    emit_event(DaemonEvent::VoiceState {
        state: "recording".into(),
        level: 0.0,
    });
}

fn handle_audio_chunk(
    mac: &str,
    data: &[u8],
    capture: &mut Option<ActiveCapture>,
    mic_writer: &Option<(String, PwMicWriter)>,
    emit_event: &Arc<dyn Fn(DaemonEvent) + Send + Sync>,
) {
    let Some(ref mut cap) = capture else {
        return;
    };
    if cap.mac != mac {
        return;
    }
    let samples = cap.decoder.push_notification(data);
    if samples.is_empty() {
        return;
    }
    if let Some((_, writer)) = mic_writer {
        writer.push_pcm(&samples);
    }
    if cap.dictate && cap.dictation_pcm.len() < MAX_DICTATION_SAMPLES {
        let take = (MAX_DICTATION_SAMPLES - cap.dictation_pcm.len()).min(samples.len());
        cap.dictation_pcm.extend_from_slice(&samples[..take]);
    }
    if cap.last_level_emit.elapsed() >= Duration::from_millis(85) {
        cap.last_level_emit = Instant::now();
        emit_event(DaemonEvent::VoiceState {
            state: "recording".into(),
            level: rms_level(&samples),
        });
    }
}

fn finish_capture_payload(
    cap: ActiveCapture,
    mic_writer: &Option<(String, PwMicWriter)>,
    dictation_worker: &DictationWorker,
    emit_event: &Arc<dyn Fn(DaemonEvent) + Send + Sync>,
) {
    if let Some((_, writer)) = mic_writer {
        writer.finish_utterance();
    }
    if cap.dictate && cap.dictation_pcm.len() >= MIN_DICTATION_SAMPLES {
        emit_event(DaemonEvent::VoiceState {
            state: "transcribing".into(),
            level: 0.0,
        });
        dictation_worker.enqueue(cap.dictation_pcm, cap.session_id);
    } else {
        emit_event(DaemonEvent::VoiceState {
            state: "idle".into(),
            level: 0.0,
        });
    }
}

fn finalize_capture_if_source_gone<F: FnMut(&str, &[u8])>(
    devices: &HashMap<String, GattChars>,
    cfg: &RemoteConfig,
    capture: &mut Option<ActiveCapture>,
    mic_writer: &Option<(String, PwMicWriter)>,
    dictation_worker: &DictationWorker,
    emit_event: &Arc<dyn Fn(DaemonEvent) + Send + Sync>,
    write_cmd: &mut F,
) {
    let gone = capture.as_ref().is_some_and(|c| {
        !devices.values().any(|d| d.mac == c.mac)
            || cfg.get(&c.mac).is_some_and(|dc| !dc.enabled || dc.voice_mode == VoiceMode::Key)
    });
    if gone {
        stop_capture_with(devices, capture, mic_writer, dictation_worker, emit_event, write_cmd);
    }
}

fn stop_capture_with<F: FnMut(&str, &[u8])>(
    devices: &HashMap<String, GattChars>,
    capture: &mut Option<ActiveCapture>,
    mic_writer: &Option<(String, PwMicWriter)>,
    dictation_worker: &DictationWorker,
    emit_event: &Arc<dyn Fn(DaemonEvent) + Send + Sync>,
    write_cmd: &mut F,
) {
    let Some(cap) = capture.take() else {
        return;
    };
    if let Some(dev) = devices.values().find(|d| d.mac == cap.mac) {
        write_cmd(&dev.tx_path, &dev.caps.mic_close_cmd());
    }
    finish_capture_payload(cap, mic_writer, dictation_worker, emit_event);
}

fn stop_capture(
    conn: &mut Connection,
    devices: &HashMap<String, GattChars>,
    capture: &mut Option<ActiveCapture>,
    mic_writer: &Option<(String, PwMicWriter)>,
    dictation_worker: &DictationWorker,
    emit_event: &Arc<dyn Fn(DaemonEvent) + Send + Sync>,
) {
    stop_capture_with(devices, capture, mic_writer, dictation_worker, emit_event, &mut |p, b| {
        let _ = write_char(conn, p, b);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::pw_mic::PcmQueue;
    use std::sync::Mutex;

    fn read_http_request(sock: &mut std::net::TcpStream) -> String {
        use std::io::Read;
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        let mut content_len = None;
        let mut header_end = None;
        loop {
            let n = sock.read(&mut tmp).unwrap_or(0);
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
            if header_end.is_none() {
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let h_end = pos + 4;
                    header_end = Some(h_end);
                    let hdr = String::from_utf8_lossy(&buf[..h_end]);
                    for line in hdr.lines() {
                        if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                            content_len = v.trim().parse::<usize>().ok();
                        }
                    }
                }
            }
            if let Some(h_end) = header_end {
                if buf.len() >= h_end + content_len.unwrap_or(0) {
                    break;
                }
            }
        }
        String::from_utf8_lossy(&buf).into_owned()
    }

    #[test]
    fn second_connected_remote_routes_audio_to_shared_mic_writer() {
        let queue = Arc::new(Mutex::new(PcmQueue::default()));
        let mic_writer = Some((
            "11:22:33:44:55:66".to_string(),
            PwMicWriter::for_test(Arc::clone(&queue)),
        ));
        let mut capture = Some(ActiveCapture {
            mac: "66:77:88:99:AA:BB".into(),
            started_at: Instant::now(),
            ptt_held: true,
            dictate: false,
            session_id: None,
            decoder: AdpcmDecoder::new(20, 16_000),
            dictation_pcm: Vec::new(),
            last_level_emit: Instant::now(),
        });
        let emit: Arc<dyn Fn(DaemonEvent) + Send + Sync> = Arc::new(|_| {});
        let frame_bytes = vec![0x11u8; 20];
        handle_audio_chunk("66:77:88:99:AA:BB", &frame_bytes, &mut capture, &mic_writer, &emit);
        let mut out = [0i16; super::super::pw_mic::FRAME_SAMPLES];
        assert!(queue.lock().unwrap().next_frame(&mut out));
        assert!(out.iter().any(|&s| s != 0));
    }

    #[test]
    fn preserves_utterance_order_across_overlapping_transcriptions() {
        use std::io::Write;
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let req_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let req_count_srv = Arc::clone(&req_count);
        let server = thread::spawn(move || {
            for stream in listener.incoming().take(4) {
                let Ok(mut s) = stream else { break };
                let raw = read_http_request(&mut s);
                let json = if raw.starts_with("GET /models ") {
                    r#"{"object":"list","data":[{"id":"openai/whisper-1","types":["transcription"]}]}"#
                } else {
                    let idx = req_count_srv.fetch_add(1, Ordering::AcqRel);
                    // Deliberately stall the FIRST transcription longer than the second.
                    if idx == 0 {
                        thread::sleep(Duration::from_millis(80));
                    }
                    if idx == 0 {
                        r#"{"text":"first "}"#
                    } else {
                        r#"{"text":"second"}"#
                    }
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    json.len(),
                    json
                );
                let _ = s.write_all(resp.as_bytes());
            }
        });

        let events = Arc::new(Mutex::new(Vec::<DaemonEvent>::new()));
        let events_cb = Arc::clone(&events);
        let worker = DictationWorker::spawn(
            format!("http://127.0.0.1:{port}"),
            Arc::new(move |ev| events_cb.lock().unwrap().push(ev)),
        );
        worker.enqueue(vec![100i16; 4000], Some(99));
        worker.enqueue(vec![200i16; 4000], Some(99));
        drop(worker); // joins worker cleanly until both finish
        let _ = server.join();

        let captured = events.lock().unwrap();
        let texts: Vec<&str> = captured
            .iter()
            .filter_map(|e| match e {
                DaemonEvent::Dictation { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(texts, vec!["first", "second"]);
        assert!(matches!(
            captured.last(),
            Some(DaemonEvent::VoiceState { state, .. }) if state == "idle"
        ));
    }

    #[test]
    fn clears_ctl_capture_when_source_disconnects_so_reconnect_starts_fresh() {
        let queue = Arc::new(Mutex::new(PcmQueue::default()));
        let mic_writer = Some((
            "66:77:88:99:AA:BB".to_string(),
            PwMicWriter::for_test(Arc::clone(&queue)),
        ));
        let events = Arc::new(Mutex::new(Vec::<DaemonEvent>::new()));
        let events_cb = Arc::clone(&events);
        let worker = DictationWorker::spawn(
            "http://127.0.0.1:0".into(),
            Arc::new(move |ev| events_cb.lock().unwrap().push(ev)),
        );
        let emit: Arc<dyn Fn(DaemonEvent) + Send + Sync> = {
            let events_cb = Arc::clone(&events);
            Arc::new(move |ev| events_cb.lock().unwrap().push(ev))
        };
        let cfg = RemoteConfig::default();

        // Capture started by CTL_START_SEARCH (`ptt_held: false`) on remote `66:77:...`.
        let mut capture = Some(ActiveCapture {
            mac: "66:77:88:99:AA:BB".into(),
            started_at: Instant::now(),
            ptt_held: false,
            dictate: false,
            session_id: None,
            decoder: AdpcmDecoder::new(20, 16_000),
            dictation_pcm: Vec::new(),
            last_level_emit: Instant::now(),
        });

        // While connected -> kept active.
        let mut devices = HashMap::new();
        devices.insert(
            "/org/bluez/hci0/dev_66_77_88_99_AA_BB".into(),
            GattChars {
                mac: "66:77:88:99:AA:BB".into(),
                name: "Remote".into(),
                services_resolved: true,
                ..GattChars::default()
            },
        );
        finalize_capture_if_source_gone(&devices, &cfg, &mut capture, &mic_writer, &worker, &emit, &mut |_, _| {});
        assert!(capture.is_some());

        // Remote disconnects (`devices` no longer contains its MAC) -> capture must finish cleanly
        // so reconnect `CTL_START_SEARCH` does not get blocked until the 30s timeout.
        devices.clear();
        finalize_capture_if_source_gone(&devices, &cfg, &mut capture, &mic_writer, &worker, &emit, &mut |_, _| {});
        assert!(capture.is_none());
        assert!(events
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, DaemonEvent::VoiceState { state, .. } if state == "idle")));
        drop(worker);
    }

    #[test]
    fn disabling_voice_during_ctl_capture_sends_mic_close_and_clears_capture() {
        let queue = Arc::new(Mutex::new(PcmQueue::default()));
        let mic_writer = Some((
            "66:77:88:99:AA:BB".to_string(),
            PwMicWriter::for_test(Arc::clone(&queue)),
        ));
        let events = Arc::new(Mutex::new(Vec::<DaemonEvent>::new()));
        let worker = DictationWorker::spawn(
            "http://127.0.0.1:0".into(),
            Arc::new({
                let events_cb = Arc::clone(&events);
                move |ev| events_cb.lock().unwrap().push(ev)
            }),
        );
        let emit: Arc<dyn Fn(DaemonEvent) + Send + Sync> = {
            let events_cb = Arc::clone(&events);
            Arc::new(move |ev| events_cb.lock().unwrap().push(ev))
        };

        let path = "/org/bluez/hci0/dev_66_77_88_99_AA_BB";
        let mut devices = HashMap::new();
        devices.insert(
            path.into(),
            GattChars {
                mac: "66:77:88:99:AA:BB".into(),
                name: "Remote".into(),
                tx_path: format!("{path}/tx"),
                services_resolved: true,
                ..GattChars::default()
            },
        );

        for disabled_by_mode in [true, false] {
            let mut cfg = RemoteConfig::default();
            let entry = cfg.get_or_insert_mut("66:77:88:99:AA:BB", "Remote");
            if disabled_by_mode {
                entry.voice_mode = VoiceMode::Key;
            } else {
                entry.enabled = false;
            }
            let mut capture = Some(ActiveCapture {
                mac: "66:77:88:99:AA:BB".into(),
                started_at: Instant::now(),
                ptt_held: false,
                dictate: false,
                session_id: None,
                decoder: AdpcmDecoder::new(20, 16_000),
                dictation_pcm: Vec::new(),
                last_level_emit: Instant::now(),
            });
            let mut sent: Vec<(String, Vec<u8>)> = Vec::new();
            let mut record_write = |p: &str, b: &[u8]| sent.push((p.to_string(), b.to_vec()));
            finalize_capture_if_source_gone(
                &devices,
                &cfg,
                &mut capture,
                &mic_writer,
                &worker,
                &emit,
                &mut record_write,
            );
            assert!(capture.is_none());
            assert_eq!(sent.len(), 1);
            assert_eq!(sent[0].0, format!("{path}/tx"));
            assert_eq!(sent[0].1, devices[path].caps.mic_close_cmd());
        }
        drop(worker);
    }

    #[test]
    fn switching_capture_between_remotes_closes_and_transcribes_first_remote() {
        use std::io::Write;
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            for stream in listener.incoming().take(2) {
                let Ok(mut s) = stream else { break };
                let raw = read_http_request(&mut s);
                let json = if raw.starts_with("GET /models ") {
                    r#"{"object":"list","data":[{"id":"openai/whisper-1","types":["transcription"]}]}"#
                } else {
                    r#"{"text":"first remote"}"#
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    json.len(),
                    json
                );
                let _ = s.write_all(resp.as_bytes());
            }
        });

        let queue = Arc::new(Mutex::new(PcmQueue::default()));
        let mut mic_writer = Some((
            "11:22:33:44:55:66".to_string(),
            PwMicWriter::for_test(Arc::clone(&queue)),
        ));
        let events = Arc::new(Mutex::new(Vec::<DaemonEvent>::new()));
        let events_cb = Arc::clone(&events);
        let worker = DictationWorker::spawn(
            format!("http://127.0.0.1:{port}"),
            Arc::new(move |ev| events_cb.lock().unwrap().push(ev)),
        );
        let emit: Arc<dyn Fn(DaemonEvent) + Send + Sync> = {
            let events_cb = Arc::clone(&events);
            Arc::new(move |ev| events_cb.lock().unwrap().push(ev))
        };

        let mut devices = HashMap::new();
        let path_a = "/org/bluez/hci0/dev_11_22_33_44_55_66";
        let path_b = "/org/bluez/hci0/dev_66_77_88_99_AA_BB";
        devices.insert(
            path_a.into(),
            GattChars {
                mac: "11:22:33:44:55:66".into(),
                name: "Remote A".into(),
                tx_path: format!("{path_a}/tx"),
                services_resolved: true,
                ..GattChars::default()
            },
        );
        devices.insert(
            path_b.into(),
            GattChars {
                mac: "66:77:88:99:AA:BB".into(),
                name: "Remote B".into(),
                tx_path: format!("{path_b}/tx"),
                services_resolved: true,
                ..GattChars::default()
            },
        );

        let mut capture = None;
        let mut sent: Vec<(String, Vec<u8>)> = Vec::new();
        let mut record_write = |p: &str, b: &[u8]| sent.push((p.to_string(), b.to_vec()));

        // Remote A starts voice dictation and streams enough audio for transcription (>= MIN_DICTATION_SAMPLES).
        begin_capture_for_device(
            path_a,
            true,
            Some(77),
            &devices,
            &mut capture,
            &mut mic_writer,
            &worker,
            &emit,
            &mut record_write,
        );
        let frame_bytes = vec![0x22u8; 20];
        for _ in 0..120 {
            handle_audio_chunk("11:22:33:44:55:66", &frame_bytes, &mut capture, &mic_writer, &emit);
        }

        // Remote B starts recording while A is still active -> A must receive MIC_CLOSE and be transcribed.
        begin_capture_for_device(
            path_b,
            true,
            Some(77),
            &devices,
            &mut capture,
            &mut mic_writer,
            &worker,
            &emit,
            &mut record_write,
        );

        assert_eq!(sent.len(), 3);
        assert_eq!(sent[0].0, format!("{path_a}/tx"));
        assert_eq!(sent[0].1, devices[path_a].caps.mic_open_cmd());
        assert_eq!(sent[1].0, format!("{path_a}/tx"));
        assert_eq!(sent[1].1, devices[path_a].caps.mic_close_cmd());
        assert_eq!(sent[2].0, format!("{path_b}/tx"));
        assert_eq!(sent[2].1, devices[path_b].caps.mic_open_cmd());
        assert_eq!(capture.as_ref().map(|c| c.mac.as_str()), Some("66:77:88:99:AA:BB"));
        assert_eq!(mic_writer.as_ref().map(|(m, _)| m.as_str()), Some("66:77:88:99:AA:BB"));

        // Delayed KeyVoiceRelease from remote A must not disturb B's capture.
        let a_should_release = capture
            .as_ref()
            .is_some_and(|c| c.mac == "11:22:33:44:55:66" && c.ptt_held);
        assert!(!a_should_release);

        drop(worker);
        let _ = server.join();
        let captured = events.lock().unwrap();
        assert!(captured.iter().any(|e| matches!(
            e,
            DaemonEvent::Dictation { text, session_id } if text == "first remote" && *session_id == Some(77)
        )));
    }
}
