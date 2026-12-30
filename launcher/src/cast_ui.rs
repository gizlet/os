//! Settings → Display (Screen Cast) and Settings → Sound (AirPlay Audio) state
//! manager and background IPC worker.
//!
//! All network discovery (`_airplay._tcp.local` & `_raop._tcp.local`) and
//! `gizlet-castd` Unix-socket calls run off the UI thread so the Launcher stays
//! responsive at 60 fps.

use gizlet_base::BgWriter;
use gizlet_cast::{
    discovery, CastConfig, CastRequest, CastResponse, PairingStore, RAOP_CODEC_ALAC,
    RAOP_CODEC_PCM, RAOP_ENC_NONE,
};
use gizlet_device::cast_status::{
    read_status, CastAudioMode, CastDevice, CastMode, CastPhase, CastProtocol, CastQuality, CastStatus,
};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

#[cfg(unix)]
type FileStamp = (u64, SystemTime, u64);
#[cfg(not(unix))]
type FileStamp = (SystemTime, u64);

fn file_stamp(path: &std::path::Path) -> Option<FileStamp> {
    let m = std::fs::metadata(path).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some((m.ino(), m.modified().ok()?, m.len()))
    }
    #[cfg(not(unix))]
    {
        Some((m.modified().ok()?, m.len()))
    }
}

/// How often the Launcher polls `/run/gizlet/cast-status.json` while casting or on Display.
const STATUS_POLL_ACTIVE: f64 = 1.0;
/// How often the Launcher polls status on other pages so the top-bar badge stays current.
const STATUS_POLL_IDLE: f64 = 3.0;
/// IPC timeout for connect / PIN verification / disconnect calls to `gizlet-castd`.
const IPC_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CastToast {
    Connected(CastMode, String),
    Disconnected(CastMode),
    Failed(String),
}

#[derive(Default)]
pub struct CastPoll {
    pub changed: bool,
    pub audio_changed: bool,
    pub toast: Option<CastToast>,
    pub open_pin: Option<CastDevice>,
    pub close_pin: bool,
    pub pin_error: Option<String>,
}

enum OpResult {
    Connected(CastStatus),
    PinRequired { device: CastDevice, status: CastStatus },
    Disconnected { prev_mode: CastMode, status: CastStatus },
    OptionsUpdated(CastStatus),
    PinFailed(String),
    Failed(String),
}

pub struct CastUi {
    pub status: CastStatus,
    pub config: CastConfig,
    /// Discovered AirPlay screen and audio receivers, once a scan finishes.
    pub devices: Option<Vec<CastDevice>>,
    pub scanning: bool,
    pub connecting_id: Option<String>,
    pub connecting_mode: Option<CastMode>,
    pub busy: bool,
    scan_rx: Option<Receiver<Vec<CastDevice>>>,
    op_rx: Option<Receiver<OpResult>>,
    /// Queued option change made while another IPC request was in flight.
    pending_options: Option<(Option<CastQuality>, Option<CastAudioMode>)>,
    last_status_poll: f64,
    last_audio_route: Option<(CastMode, String, CastAudioMode)>,
    simulated: bool,
    sim_paired: HashSet<String>,
    /// In-memory cache of saved AirPlay 2 pairings so `is_paired()` never reads TF card per frame.
    paired: PairingStore,
    paired_stamp: Option<FileStamp>,
    writer: Option<Arc<BgWriter>>,
    prefix: PathBuf,
}

impl CastUi {
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn new(prefix: PathBuf) -> Self {
        Self::with_writer(prefix, None)
    }

    pub fn with_writer(prefix: PathBuf, writer: Option<Arc<BgWriter>>) -> Self {
        let simulated = std::env::var("GIZLET_FAKE_DEVICES").is_ok_and(|v| v == "1");
        let config = CastConfig::load(&prefix);
        let default_status = CastStatus {
            quality: config.quality,
            audio_mode: config.audio_mode,
            ..CastStatus::default()
        };
        let status = if simulated {
            default_status
        } else {
            read_status(&prefix).unwrap_or(default_status)
        };
        let last_audio_route = status
            .active_audio_name()
            .map(|name| (status.mode, name.to_string(), status.audio_mode));
        let (paired, paired_stamp) = if simulated {
            (PairingStore::default(), None)
        } else {
            let stamp = file_stamp(&PairingStore::path(&prefix));
            let store = if stamp.is_some() { PairingStore::load(&prefix) } else { PairingStore::default() };
            (store, stamp)
        };
        CastUi {
            status,
            config,
            devices: None,
            scanning: false,
            connecting_id: None,
            connecting_mode: None,
            busy: false,
            scan_rx: None,
            op_rx: None,
            pending_options: None,
            last_status_poll: f64::NEG_INFINITY,
            last_audio_route,
            simulated,
            sim_paired: HashSet::new(),
            paired,
            paired_stamp,
            writer,
            prefix,
        }
    }

    fn persist_config(&self) {
        if let Some(writer) = &self.writer {
            if let Ok(bytes) = serde_json::to_vec_pretty(&self.config) {
                writer.write_atomic(CastConfig::path(&self.prefix), bytes);
            }
        } else {
            let _ = self.config.save(&self.prefix);
        }
    }

    fn refresh_paired_if_changed(&mut self, force: bool) {
        if self.simulated {
            return;
        }
        let stamp = file_stamp(&PairingStore::path(&self.prefix));
        if force || stamp != self.paired_stamp {
            self.paired_stamp = stamp;
            self.paired = if stamp.is_some() {
                PairingStore::load(&self.prefix)
            } else {
                PairingStore::default()
            };
        }
    }

    pub fn is_casting(&self) -> bool {
        self.status.is_casting()
    }

    pub fn is_screen_casting(&self) -> bool {
        self.status.is_screen_casting()
    }

    pub fn is_audio_casting(&self) -> bool {
        self.status.is_audio_casting()
    }

    pub fn is_connecting(&self) -> bool {
        self.connecting_id.is_some() || self.status.phase == CastPhase::Connecting
    }

    pub fn is_connecting_screen(&self) -> bool {
        self.is_connecting() && self.connecting_mode.unwrap_or(self.status.mode) == CastMode::Screen
    }

    pub fn is_connecting_audio(&self) -> bool {
        self.is_connecting() && self.connecting_mode.unwrap_or(self.status.mode) == CastMode::Audio
    }

    pub fn active_device(&self) -> Option<&CastDevice> {
        self.is_casting().then(|| self.status.device.as_ref()).flatten()
    }

    pub fn active_screen_device(&self) -> Option<&CastDevice> {
        self.is_screen_casting().then(|| self.status.device.as_ref()).flatten()
    }

    pub fn active_audio_cast_device(&self) -> Option<&CastDevice> {
        self.is_audio_casting().then(|| self.status.device.as_ref()).flatten()
    }

    pub fn active_audio_name(&self) -> Option<&str> {
        self.status.active_audio_name()
    }

    pub fn screen_devices(&self) -> Option<Vec<&CastDevice>> {
        self.devices.as_ref().map(|list| {
            list.iter()
                .filter(|d| d.supports_screen && discovery::is_castable_device(d))
                .collect()
        })
    }

    pub fn audio_devices(&self) -> Option<Vec<&CastDevice>> {
        self.devices.as_ref().map(|list| {
            list.iter()
                .filter(|d| d.supports_audio && discovery::is_castable_device(d))
                .collect()
        })
    }

    /// Returns whether `device` is known to already have saved AirPlay 2 credentials.
    pub fn is_paired(&self, device: &CastDevice) -> bool {
        if self.simulated {
            return self.sim_paired.contains(&device.id);
        }
        self.paired.get(&device.id).is_some()
    }

    /// Starts scanning `_airplay._tcp.local` and `_raop._tcp.local` on a background thread.
    pub fn scan(&mut self) {
        if self.scanning {
            return;
        }
        self.scanning = true;
        let (tx, rx) = mpsc::channel();
        let simulated = self.simulated;
        std::thread::spawn(move || {
            let devices = if simulated {
                std::thread::sleep(Duration::from_millis(350));
                simulated_devices()
            } else {
                discovery::scan_all(gizlet_cast::SCAN_TIMEOUT).unwrap_or_default()
            };
            let _ = tx.send(devices);
        });
        self.scan_rx = Some(rx);
    }

    /// Starts connecting to `device` in `mode` (`Screen` or `Audio`).
    /// On-demand starts `gizlet-castd` if needed.
    pub fn connect(&mut self, device: CastDevice, mode: CastMode) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.connecting_id = Some(device.id.clone());
        self.connecting_mode = Some(mode);
        let quality = self.config.quality;
        let audio_mode = match mode {
            CastMode::Screen => self.config.audio_mode,
            CastMode::Audio => CastAudioMode::TvOnly,
        };
        let (tx, rx) = mpsc::channel();

        if self.simulated {
            let needs_pin = device.requires_pin && !self.sim_paired.contains(&device.id);
            let res = if needs_pin {
                let status = CastStatus {
                    phase: CastPhase::PinRequired,
                    mode,
                    device: Some(device.clone()),
                    quality,
                    audio_mode,
                    audio_supported: true,
                    audio_active: false,
                    ..CastStatus::default()
                };
                OpResult::PinRequired { device, status }
            } else {
                let status = CastStatus {
                    phase: CastPhase::Casting,
                    mode,
                    device: Some(device),
                    quality,
                    audio_mode,
                    audio_supported: true,
                    audio_active: true,
                    ..CastStatus::default()
                };
                OpResult::Connected(status)
            };
            let _ = tx.send(res);
        } else {
            let prefix = self.prefix.clone();
            std::thread::spawn(move || {
                let req = CastRequest::Connect { device: device.clone(), mode };
                let res = match gizlet_cast::request(&prefix, &req, IPC_TIMEOUT) {
                    Ok(CastResponse::Status(status)) => match status.phase {
                        CastPhase::PinRequired => {
                            let dev = status.device.clone().unwrap_or(device);
                            OpResult::PinRequired { device: dev, status }
                        }
                        CastPhase::Casting | CastPhase::Reconnecting => OpResult::Connected(status),
                        _ => {
                            if let Some(err) = status.error.clone() {
                                OpResult::Failed(err)
                            } else {
                                OpResult::Connected(status)
                            }
                        }
                    },
                    Ok(CastResponse::Error(message)) => OpResult::Failed(message),
                    Ok(CastResponse::Devices(_)) => OpResult::Failed("unexpected daemon response".into()),
                    Err(e) => OpResult::Failed(e),
                };
                let _ = tx.send(res);
            });
        }
        self.op_rx = Some(rx);
    }

    /// Submits a 4-digit PIN for the pending AirPlay 2 pairing session.
    pub fn submit_pin(&mut self, device_id: String, pin: String) {
        if self.busy {
            return;
        }
        self.busy = true;
        let (tx, rx) = mpsc::channel();
        if self.simulated {
            let dev = self.status.device.clone();
            let mode = self.status.mode;
            let quality = self.config.quality;
            let audio_mode = match mode {
                CastMode::Screen => self.config.audio_mode,
                CastMode::Audio => CastAudioMode::TvOnly,
            };
            let res = if pin == "0000" {
                OpResult::PinFailed("wrong PIN".into())
            } else {
                self.sim_paired.insert(device_id);
                OpResult::Connected(CastStatus {
                    phase: CastPhase::Casting,
                    mode,
                    device: dev,
                    quality,
                    audio_mode,
                    audio_supported: true,
                    audio_active: true,
                    ..CastStatus::default()
                })
            };
            let _ = tx.send(res);
        } else {
            let prefix = self.prefix.clone();
            std::thread::spawn(move || {
                let res = match gizlet_cast::request(&prefix, &CastRequest::SubmitPin { device_id, pin }, IPC_TIMEOUT) {
                    Ok(CastResponse::Status(status)) => {
                        if status.is_casting() {
                            OpResult::Connected(status)
                        } else {
                            OpResult::PinFailed(status.error.unwrap_or_else(|| "wrong PIN".into()))
                        }
                    }
                    Ok(CastResponse::Error(message)) => {
                        let retryable = read_status(&prefix)
                            .is_some_and(|s| s.phase == CastPhase::PinRequired);
                        if retryable {
                            OpResult::PinFailed(message)
                        } else {
                            OpResult::Failed(message)
                        }
                    }
                    Ok(_) => OpResult::PinFailed("unexpected daemon response".into()),
                    Err(e) => OpResult::PinFailed(e),
                };
                let _ = tx.send(res);
            });
        }
        self.op_rx = Some(rx);
    }

    /// Cancels an active PIN prompt.
    pub fn cancel_pin(&mut self) {
        self.connecting_id = None;
        self.connecting_mode = None;
        if self.simulated {
            self.status.phase = CastPhase::Idle;
            self.status.mode = CastMode::Screen;
            self.status.device = None;
            return;
        }
        let prefix = self.prefix.clone();
        std::thread::spawn(move || {
            let _ = gizlet_cast::request(&prefix, &CastRequest::CancelPin, Duration::from_secs(3));
        });
    }

    /// Stops casting or cancels an in-progress connection.
    pub fn disconnect(&mut self) {
        let prev_mode = self.connecting_mode.unwrap_or(self.status.mode);
        self.connecting_id = None;
        self.connecting_mode = None;
        self.pending_options = None;
        if self.simulated {
            self.busy = false;
            self.op_rx = None;
            self.status.phase = CastPhase::Idle;
            self.status.mode = CastMode::Screen;
            self.status.device = None;
            self.status.audio_active = false;
            self.status.error = None;
            return;
        }
        self.busy = true;
        let (tx, rx) = mpsc::channel();
        let prefix = self.prefix.clone();
        std::thread::spawn(move || {
            let res = match gizlet_cast::request(&prefix, &CastRequest::Disconnect, Duration::from_secs(5)) {
                Ok(CastResponse::Status(s)) => OpResult::Disconnected { prev_mode, status: s },
                Ok(CastResponse::Error(message)) => OpResult::Failed(message),
                Ok(_) => OpResult::Disconnected { prev_mode, status: CastStatus::default() },
                Err(e) => OpResult::Failed(e),
            };
            let _ = tx.send(res);
        });
        self.op_rx = Some(rx);
    }

    /// Updates quality preset, persists it, and applies it to a running daemon.
    pub fn set_quality(&mut self, quality: CastQuality) {
        if self.config.quality == quality {
            return;
        }
        self.config.quality = quality;
        self.persist_config();
        if self.simulated {
            self.status.quality = quality;
            return;
        }
        if self.busy {
            let entry = self.pending_options.get_or_insert((None, None));
            entry.0 = Some(quality);
        } else if self.is_casting() || read_status(&self.prefix).is_some() {
            self.send_options(Some(quality), None);
        }
    }

    /// Updates audio routing mode, persists it, and applies it to a running daemon.
    /// Keeps `self.status.audio_mode` at the daemon's acknowledged route until the
    /// IPC response arrives so the Launcher reflects the active PipeWire cast mode
    /// once `gizlet-castd` has switched streams.
    pub fn set_audio_mode(&mut self, audio_mode: CastAudioMode) {
        if self.config.audio_mode == audio_mode {
            return;
        }
        self.config.audio_mode = audio_mode;
        self.persist_config();
        if self.simulated {
            self.status.audio_mode = audio_mode;
            return;
        }
        if self.busy {
            let entry = self.pending_options.get_or_insert((None, None));
            entry.1 = Some(audio_mode);
        } else if self.is_casting() || read_status(&self.prefix).is_some() {
            self.send_options(None, Some(audio_mode));
        }
    }

    fn send_options(&mut self, quality: Option<CastQuality>, audio_mode: Option<CastAudioMode>) {
        self.busy = true;
        let (tx, rx) = mpsc::channel();
        let prefix = self.prefix.clone();
        std::thread::spawn(move || {
            let res = match gizlet_cast::request(&prefix, &CastRequest::SetOptions { quality, audio_mode }, Duration::from_secs(5)) {
                Ok(CastResponse::Status(s)) => OpResult::OptionsUpdated(s),
                Ok(CastResponse::Error(message)) => OpResult::Failed(message),
                Ok(_) => OpResult::OptionsUpdated(CastStatus::default()),
                Err(e) => OpResult::Failed(e),
            };
            let _ = tx.send(res);
        });
        self.op_rx = Some(rx);
    }

    /// Polls background workers and refreshes live daemon status.
    pub fn poll(&mut self, now: f64, display_open: bool) -> CastPoll {
        let mut out = CastPoll::default();

        if let Some(rx) = &self.scan_rx {
            match rx.try_recv() {
                Ok(devices) => {
                    self.devices = Some(devices);
                    self.scanning = false;
                    self.scan_rx = None;
                    out.changed = true;
                }
                Err(TryRecvError::Disconnected) => {
                    self.devices = Some(Vec::new());
                    self.scanning = false;
                    self.scan_rx = None;
                    out.changed = true;
                }
                Err(TryRecvError::Empty) => {}
            }
        }

        if let Some(rx) = &self.op_rx {
            match rx.try_recv() {
                Ok(res) => {
                    self.op_rx = None;
                    self.busy = false;
                    out.changed = true;
                    match res {
                        OpResult::Connected(status) => {
                            let mode = status.mode;
                            let name = status.device.as_ref().map(|d| d.name.clone()).unwrap_or_default();
                            self.status = status;
                            self.connecting_id = None;
                            self.connecting_mode = None;
                            self.refresh_paired_if_changed(true);
                            out.close_pin = true;
                            out.toast = Some(CastToast::Connected(mode, name));
                        }
                        OpResult::PinRequired { device, status } => {
                            self.status = status;
                            self.connecting_id = None;
                            self.connecting_mode = None;
                            out.open_pin = Some(device);
                        }
                        OpResult::Disconnected { prev_mode, status } => {
                            self.pending_options = None;
                            self.status = status;
                            self.connecting_id = None;
                            self.connecting_mode = None;
                            out.close_pin = true;
                            out.toast = Some(CastToast::Disconnected(prev_mode));
                        }
                        OpResult::OptionsUpdated(status) => {
                            self.status = status;
                        }
                        OpResult::PinFailed(msg) => {
                            out.pin_error = Some(msg);
                        }
                        OpResult::Failed(msg) => {
                            self.connecting_id = None;
                            self.connecting_mode = None;
                            if let Some(live) = (!self.simulated).then(|| read_status(&self.prefix)).flatten() {
                                self.status = live;
                            } else if self.status.is_active() {
                                self.status.phase = CastPhase::Idle;
                                self.status.mode = CastMode::Screen;
                                self.status.device = None;
                                self.status.audio_active = false;
                            }
                            out.close_pin = true;
                            out.toast = Some(CastToast::Failed(msg));
                        }
                    }
                }
                Err(TryRecvError::Disconnected) => {
                    self.op_rx = None;
                    self.busy = false;
                    self.connecting_id = None;
                    self.connecting_mode = None;
                    out.changed = true;
                }
                Err(TryRecvError::Empty) => {}
            }
        }

        // Flush any option updates queued while an IPC request was in flight.
        if !self.busy && !self.simulated {
            if let Some((q, m)) = self.pending_options.take() {
                if (q.is_some() || m.is_some()) && (self.is_casting() || read_status(&self.prefix).is_some()) {
                    self.send_options(q, m);
                }
            }
        }

        // Periodically read `/run/gizlet/cast-status.json` so external state
        // changes (auto-disconnect on suspend, receiver drop, reconnect) appear
        // without blocking the UI thread.
        let interval = if display_open || self.is_casting() {
            STATUS_POLL_ACTIVE
        } else {
            STATUS_POLL_IDLE
        };
        if !self.simulated && !self.busy && now - self.last_status_poll >= interval {
            self.last_status_poll = now;
            if display_open {
                self.refresh_paired_if_changed(false);
            }
            let live = read_status(&self.prefix).unwrap_or_else(|| CastStatus {
                quality: self.config.quality,
                audio_mode: self.config.audio_mode,
                ..CastStatus::default()
            });
            if live != self.status {
                let was_casting = self.is_casting();
                let prev_mode = self.status.mode;
                self.status = live;
                out.changed = true;
                if was_casting && !self.is_casting() {
                    if let Some(err) = self.status.error.clone() {
                        out.toast = Some(CastToast::Failed(err));
                    } else {
                        out.toast = Some(CastToast::Disconnected(prev_mode));
                    }
                }
            }
        }

        let current_audio = self
            .status
            .active_audio_name()
            .map(|name| (self.status.mode, name.to_string(), self.status.audio_mode));
        if current_audio != self.last_audio_route {
            self.last_audio_route = current_audio;
            out.audio_changed = true;
            out.changed = true;
        }

        out
    }

    #[cfg(test)]
    pub fn set_simulated_for_test(&mut self, devices: Vec<CastDevice>) {
        self.simulated = true;
        self.devices = Some(devices);
        self.scanning = false;
    }
}

pub fn simulated_devices() -> Vec<CastDevice> {
    vec![
        CastDevice {
            id: "11:22:33:44:55:66".into(),
            name: "客厅的小米电视 S85".into(),
            address: "192.168.1.69".into(),
            port: 47000,
            raop_port: Some(47000),
            model: "AppleTV3,2".into(),
            protocol: CastProtocol::AirPlay1,
            requires_pin: false,
            supports_screen: true,
            supports_audio: true,
            raop_codecs: RAOP_CODEC_ALAC,
            raop_encryption: RAOP_ENC_NONE,
            acl_restricted: false,
        },
        CastDevice {
            id: "AA:BB:CC:DD:EE:01".into(),
            name: "MiProjA1-45791".into(),
            address: "192.168.1.72".into(),
            port: 47000,
            raop_port: Some(47000),
            model: "AppleTV3,2".into(),
            protocol: CastProtocol::AirPlay1,
            requires_pin: false,
            supports_screen: true,
            supports_audio: true,
            raop_codecs: RAOP_CODEC_ALAC,
            raop_encryption: RAOP_ENC_NONE,
            acl_restricted: false,
        },
        CastDevice {
            id: "AA:BB:CC:DD:EE:02".into(),
            name: "Living Room Apple TV".into(),
            address: "192.168.4.21".into(),
            port: 7000,
            raop_port: Some(7000),
            model: "AppleTV14,1".into(),
            protocol: CastProtocol::AirPlay2,
            requires_pin: true,
            supports_screen: true,
            supports_audio: true,
            raop_codecs: RAOP_CODEC_PCM | RAOP_CODEC_ALAC,
            raop_encryption: RAOP_ENC_NONE,
            acl_restricted: false,
        },
        CastDevice {
            id: "D6:E3:38:31:30:3F".into(),
            name: "HomePod Mini".into(),
            address: "192.168.1.80".into(),
            port: 7000,
            raop_port: Some(7000),
            model: "AudioAccessory5,1".into(),
            protocol: CastProtocol::AirPlay2,
            requires_pin: false,
            supports_screen: false,
            supports_audio: true,
            raop_codecs: RAOP_CODEC_PCM | RAOP_CODEC_ALAC,
            raop_encryption: RAOP_ENC_NONE,
            acl_restricted: false,
        },
        CastDevice {
            id: "40:72:18:5B:F7:80".into(),
            name: "JBL BAR 1300".into(),
            address: "192.168.1.81".into(),
            port: 7000,
            raop_port: Some(7000),
            model: "JBL BAR 1300".into(),
            protocol: CastProtocol::AirPlay2,
            requires_pin: false,
            supports_screen: false,
            supports_audio: true,
            raop_codecs: RAOP_CODEC_PCM | RAOP_CODEC_ALAC,
            raop_encryption: RAOP_ENC_NONE,
            acl_restricted: false,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;

    #[test]
    #[cfg_attr(feature = "gizlet-os", ignore = "Gizlet OS keeps the cast socket in the device's /run/gizlet")]
    fn queued_options_flush_after_in_flight_ipc_completes() {
        let dir = std::env::temp_dir().join(format!(
            "gizlet-cast-ui-queue-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let sock_path = gizlet_cast::socket_path(&dir);
        std::fs::create_dir_all(sock_path.parent().unwrap()).unwrap();
        let _ = std::fs::remove_file(&sock_path);
        let listener = UnixListener::bind(&sock_path).unwrap();

        let (release_tx, release_rx) = mpsc::channel::<()>();
        let (release2_tx, release2_rx) = mpsc::channel::<()>();
        let (seen_tx, seen_rx) = mpsc::channel::<(Option<CastQuality>, Option<CastAudioMode>)>();

        let server = std::thread::spawn(move || {
            let mut cur_q = CastQuality::Smooth;
            let mut cur_m = CastAudioMode::TvOnly;
            let dev = simulated_devices()[0].clone();
            for idx in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut line = String::new();
                BufReader::new(stream.try_clone().unwrap()).read_line(&mut line).unwrap();
                let req: CastRequest = serde_json::from_str(&line).unwrap();
                if idx == 0 {
                    // Hold first response until UI queues additional option changes.
                    let _ = release_rx.recv();
                } else {
                    // Hold second response so we verify `audio_changed` waits for daemon ack.
                    let _ = release2_rx.recv();
                }
                if let CastRequest::SetOptions { quality, audio_mode } = req {
                    if let Some(q) = quality {
                        cur_q = q;
                    }
                    if let Some(m) = audio_mode {
                        cur_m = m;
                    }
                    let _ = seen_tx.send((quality, audio_mode));
                }
                let resp = CastResponse::Status(CastStatus {
                    phase: CastPhase::Casting,
                    device: Some(dev.clone()),
                    quality: cur_q,
                    audio_mode: cur_m,
                    audio_supported: true,
                    audio_active: true,
                    ..CastStatus::default()
                });
                let mut wire = serde_json::to_vec(&resp).unwrap();
                wire.push(b'\n');
                stream.write_all(&wire).unwrap();
            }
        });

        let mut ui = CastUi::new(dir.clone());
        ui.simulated = false;
        let dev = simulated_devices()[0].clone();
        ui.status.phase = CastPhase::Casting;
        ui.status.device = Some(dev.clone());
        ui.status.audio_active = true;
        ui.last_audio_route = Some((CastMode::Screen, dev.name.clone(), CastAudioMode::TvOnly));

        // First change starts IPC #1 (held open by server).
        ui.set_quality(CastQuality::Standard);
        assert!(ui.busy);

        // Rapid follow-up changes while IPC #1 is in flight update `config` immediately
        // for UI display, queue the IPC, and do NOT emit `audio_changed` before daemon ack.
        ui.set_quality(CastQuality::Smooth);
        ui.set_audio_mode(CastAudioMode::Both);
        assert_eq!(ui.config.quality, CastQuality::Smooth);
        assert_eq!(ui.config.audio_mode, CastAudioMode::Both);
        assert_eq!(ui.status.audio_mode, CastAudioMode::TvOnly);
        assert!(!ui.poll(0.1, true).audio_changed, "must not reset audio before daemon ack");

        // Release IPC #1; polling finishes #1 and launches queued IPC #2 (held on release2).
        release_tx.send(()).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        let mut received = Vec::new();
        while received.is_empty() && std::time::Instant::now() < deadline {
            let p = ui.poll(1.0, true);
            assert!(!p.audio_changed, "still waiting for IPC #2 to apply Both");
            while let Ok(item) = seen_rx.try_recv() {
                received.push(item);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        // Poll until IPC #2 has been launched (`pending_options` consumed, `busy` still true).
        let deadline_q = std::time::Instant::now() + Duration::from_secs(3);
        while ui.pending_options.is_some() && std::time::Instant::now() < deadline_q {
            assert!(!ui.poll(1.2, true).audio_changed);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(ui.busy);
        assert!(!ui.poll(1.5, true).audio_changed, "IPC #2 still delayed; must not reset early");

        // Release IPC #2; daemon now acknowledges `Both` and `poll()` emits `audio_changed` once.
        release2_tx.send(()).unwrap();
        let mut audio_resets = 0usize;
        let deadline2 = std::time::Instant::now() + Duration::from_secs(3);
        while (ui.busy || received.len() < 2) && std::time::Instant::now() < deadline2 {
            if ui.poll(2.0, true).audio_changed {
                audio_resets += 1;
            }
            while let Ok(item) = seen_rx.try_recv() {
                received.push(item);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        // Subsequent polls after acknowledgment emit no duplicate reset.
        assert!(!ui.poll(2.1, true).audio_changed);
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(audio_resets, 1, "audio_changed must fire exactly once on daemon acknowledgment");
        assert_eq!(
            received,
            vec![
                (Some(CastQuality::Standard), None),
                (Some(CastQuality::Smooth), Some(CastAudioMode::Both)),
            ]
        );
        assert_eq!(ui.status.quality, CastQuality::Smooth);
        assert_eq!(ui.status.audio_mode, CastAudioMode::Both);
    }

    #[test]
    fn screen_and_audio_lists_exclude_macos_and_acl_restricted_devices() {
        let dir = std::env::temp_dir().join(format!("gizlet-cast-ui-filter-{}", std::process::id()));
        let mut ui = CastUi::new(dir.clone());
        let mut devs = simulated_devices();
        devs.push(CastDevice {
            id: "16:2B:44:99:AA:2C".into(),
            name: "idy's MacBook Pro".into(),
            address: "192.168.1.21".into(),
            port: 7000,
            raop_port: Some(7000),
            model: "Mac14,5".into(),
            protocol: CastProtocol::AirPlay2,
            requires_pin: false,
            supports_screen: true,
            supports_audio: true,
            raop_codecs: RAOP_CODEC_PCM | RAOP_CODEC_ALAC,
            raop_encryption: RAOP_ENC_NONE,
            acl_restricted: false,
        });
        devs.push(CastDevice {
            id: "D6:E3:38:31:30:99".into(),
            name: "Locked HomePod Mini".into(),
            address: "192.168.1.89".into(),
            port: 7000,
            raop_port: Some(7000),
            model: "AudioAccessory5,1".into(),
            protocol: CastProtocol::AirPlay2,
            requires_pin: false,
            supports_screen: false,
            supports_audio: true,
            raop_codecs: RAOP_CODEC_PCM | RAOP_CODEC_ALAC,
            raop_encryption: RAOP_ENC_NONE,
            acl_restricted: true,
        });
        ui.set_simulated_for_test(devs);

        let screens = ui.screen_devices().unwrap();
        assert!(!screens.iter().any(|d| d.name.contains("MacBook")));
        assert!(screens.iter().any(|d| d.name == "Living Room Apple TV"));
        assert!(screens.iter().any(|d| d.name == "客厅的小米电视 S85"));

        let audios = ui.audio_devices().unwrap();
        assert!(!audios.iter().any(|d| d.name.contains("MacBook")));
        assert!(!audios.iter().any(|d| d.name == "Locked HomePod Mini"));
        assert!(audios.iter().any(|d| d.name == "HomePod Mini"));
        assert!(audios.iter().any(|d| d.name == "JBL BAR 1300"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
