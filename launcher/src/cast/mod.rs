//! System-level wireless casting: AirPlay screen mirroring (AirPlay 1 Raw &
//! AirPlay 2 HAP) and AirPlay audio-only output (AirPlay 2 HAP & AirPlay 1 RAOP).
//!
//! Architecture:
//! - `gizlet-castd` runs as an independent root systemd service (`gizlet-launcher --castd`)
//!   inside Runtime 1 so it has `CAP_SYS_ADMIN` for DRM/KMS scanout capture,
//!   access to Runtime 1's BSD `libopenh264` + GStreamer plugins and `libpipewire`,
//!   and survives Launcher <-> game transitions without dropping the TV session.
//! - The Launcher communicates over `/run/gizlet/cast.sock` (JSON lines) and
//!   reads `/run/gizlet/cast-status.json` for zero-blocking status bar & audio
//!   routing checks.

pub mod airplay;
pub mod alac;
pub mod audio;
pub mod bplist;
pub mod capture;
pub mod crypto;
pub mod daemon;
pub mod discovery;
pub mod tlv8;

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const UNIT: &str = "gizlet-castd.service";
pub const UNIT_FILE: &str = "/usr/lib/systemd/system/gizlet-castd.service";
pub const SCAN_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CastProtocol {
    AirPlay1,
    AirPlay2,
}

/// Active AirPlay streaming mode:
/// - `Screen`: H.264 screen mirroring + synchronized ALAC audio (Settings → Display).
/// - `Audio`: Audio-only streaming with no screen capture (Settings → Sound).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CastMode {
    #[default]
    Screen,
    Audio,
}

/// RAOP `_raop._tcp` audio codec bitmask parsed from TXT `cn=`.
pub const RAOP_CODEC_PCM: u8 = 1 << 0;
pub const RAOP_CODEC_ALAC: u8 = 1 << 1;

/// RAOP `_raop._tcp` encryption bitmask parsed from TXT `et=`.
pub const RAOP_ENC_NONE: u8 = 1 << 0;
pub const RAOP_ENC_RSA: u8 = 1 << 1;
pub const RAOP_ENC_FAIRPLAY: u8 = 1 << 3;
pub const RAOP_ENC_MFI: u8 = 1 << 4;
pub const RAOP_ENC_FAIRPLAY_V25: u8 = 1 << 5;

fn default_true() -> bool {
    true
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CastQuality {
    /// 512x384 @ 25 fps (1200 kbps): default on R36MAX2, keeps 3D gameplay at full clock.
    #[default]
    Smooth,
    /// 640x480 @ 30 fps (1800 kbps): sharper text/2D games.
    Standard,
}

impl CastQuality {
    pub fn dimensions(self) -> (usize, usize) {
        match self {
            CastQuality::Smooth => (512, 384),
            CastQuality::Standard => (640, 480),
        }
    }

    pub fn fps(self) -> u32 {
        match self {
            CastQuality::Smooth => 25,
            CastQuality::Standard => 30,
        }
    }

    pub fn kbps(self) -> u32 {
        match self {
            CastQuality::Smooth => 1200,
            CastQuality::Standard => 1800,
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            CastQuality::Smooth => CastQuality::Standard,
            CastQuality::Standard => CastQuality::Smooth,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CastAudioMode {
    #[default]
    TvOnly,
    Both,
}

impl CastAudioMode {
    pub fn toggle(self) -> Self {
        match self {
            CastAudioMode::TvOnly => CastAudioMode::Both,
            CastAudioMode::Both => CastAudioMode::TvOnly,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CastDevice {
    pub id: String,
    pub name: String,
    pub address: String,
    pub port: u16,
    #[serde(default)]
    pub raop_port: Option<u16>,
    #[serde(default)]
    pub model: String,
    pub protocol: CastProtocol,
    #[serde(default)]
    pub requires_pin: bool,
    #[serde(default = "default_true")]
    pub supports_screen: bool,
    #[serde(default = "default_true")]
    pub supports_audio: bool,
    #[serde(default)]
    pub raop_codecs: u8,
    #[serde(default)]
    pub raop_encryption: u8,
    #[serde(default)]
    pub acl_restricted: bool,
}

impl CastDevice {
    /// Port to connect to for audio-only streaming: prefers the advertised
    /// `_raop._tcp` port for AirPlay 1 receivers (which may differ from the
    /// `_airplay._tcp` port), and the primary AirPlay port for AirPlay 2.
    pub fn audio_port(&self) -> u16 {
        match self.protocol {
            CastProtocol::AirPlay1 => self.raop_port.unwrap_or(self.port),
            CastProtocol::AirPlay2 => self.port,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CastPhase {
    #[default]
    Idle,
    Connecting,
    PinRequired,
    Casting,
    Reconnecting,
    Error,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CastStatus {
    pub pid: u32,
    pub phase: CastPhase,
    #[serde(default)]
    pub mode: CastMode,
    #[serde(default)]
    pub device: Option<CastDevice>,
    #[serde(default)]
    pub quality: CastQuality,
    #[serde(default)]
    pub audio_mode: CastAudioMode,
    #[serde(default)]
    pub audio_supported: bool,
    #[serde(default)]
    pub audio_active: bool,
    #[serde(default)]
    pub rga_active: bool,
    #[serde(default)]
    pub error: Option<String>,
}

impl CastStatus {
    pub fn is_active(&self) -> bool {
        matches!(
            self.phase,
            CastPhase::Connecting | CastPhase::PinRequired | CastPhase::Casting | CastPhase::Reconnecting
        )
    }

    pub fn is_casting(&self) -> bool {
        matches!(self.phase, CastPhase::Casting | CastPhase::Reconnecting)
    }

    pub fn is_screen_casting(&self) -> bool {
        self.is_casting() && self.mode == CastMode::Screen
    }

    pub fn is_audio_casting(&self) -> bool {
        self.is_casting() && self.mode == CastMode::Audio
    }

    pub fn active_audio_name(&self) -> Option<&str> {
        if self.is_casting() && self.audio_active {
            self.device.as_ref().map(|d| d.name.as_str())
        } else {
            None
        }
    }
}

/// Internal protocol backend abstraction so future streaming protocols can be
/// added without altering capture, audio routing, or IPC.
pub trait CastSink: Send {
    fn send_video_au(&mut self, annex_b: &[u8]) -> Result<(), String>;
    fn send_audio_pcm(&mut self, pcm_s16le: &[u8]) -> Result<(), String>;
    fn keepalive(&mut self) -> Result<(), String>;
    fn teardown(&mut self);
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CastConfig {
    #[serde(default)]
    pub quality: CastQuality,
    #[serde(default)]
    pub audio_mode: CastAudioMode,
}

impl CastConfig {
    pub fn path(prefix: &Path) -> PathBuf {
        prefix.join("device/settings/cast/config.json")
    }

    pub fn load(prefix: &Path) -> Self {
        fs::read(Self::path(prefix))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, prefix: &Path) -> std::io::Result<()> {
        crate::write_atomic(&Self::path(prefix), &serde_json::to_vec_pretty(self)?)
    }
}

/// Persisted AirPlay 2 HAP long-term pairing record for one receiver.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredPairing {
    pub client_id: String,
    pub client_seed_hex: String,
    pub server_ltpk_hex: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PairingStore {
    #[serde(default)]
    pub devices: BTreeMap<String, StoredPairing>,
}

impl PairingStore {
    pub fn path(prefix: &Path) -> PathBuf {
        prefix.join("device/settings/cast/pairings.json")
    }

    pub fn load(prefix: &Path) -> Self {
        fs::read(Self::path(prefix))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, prefix: &Path) -> std::io::Result<()> {
        crate::write_atomic(&Self::path(prefix), &serde_json::to_vec_pretty(self)?)
    }

    pub fn get(&self, device_id: &str) -> Option<&StoredPairing> {
        self.devices.get(&device_id.to_ascii_lowercase())
    }

    pub fn insert(&mut self, device_id: &str, pairing: StoredPairing) {
        self.devices.insert(device_id.to_ascii_lowercase(), pairing);
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum CastRequest {
    Status,
    Scan,
    Connect {
        device: CastDevice,
        #[serde(default)]
        mode: CastMode,
    },
    SubmitPin { device_id: String, pin: String },
    CancelPin,
    Disconnect,
    SetOptions {
        #[serde(default)]
        quality: Option<CastQuality>,
        #[serde(default)]
        audio_mode: Option<CastAudioMode>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum CastResponse {
    Status(CastStatus),
    Devices(Vec<CastDevice>),
    Error(String),
}

pub fn run_dir(prefix: &Path) -> PathBuf {
    if cfg!(feature = "gizlet-os") {
        PathBuf::from("/run/gizlet")
    } else {
        prefix.join("run")
    }
}

pub fn socket_path(prefix: &Path) -> PathBuf {
    run_dir(prefix).join("cast.sock")
}

pub fn status_path(prefix: &Path) -> PathBuf {
    run_dir(prefix).join("cast-status.json")
}

fn alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        if pid == 0 {
            return false;
        }
        unsafe { libc::kill(pid as libc::pid_t, 0) == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM) }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

/// Reads the live status written by `gizlet-castd`, returning `None` if the
/// daemon is not running.
pub fn read_status(prefix: &Path) -> Option<CastStatus> {
    let status: CastStatus = fs::read(status_path(prefix))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())?;
    alive(status.pid).then_some(status)
}

/// Returns the active cast target name when `gizlet-castd` is actively
/// capturing system audio over PipeWire.
pub fn active_audio_device(prefix: &Path) -> Option<String> {
    read_status(prefix).and_then(|s| s.active_audio_name().map(str::to_string))
}

/// Builds the `systemd-run` arguments for launching `gizlet-castd` as a
/// transient unit on cards whose read-only rootfs predates `gizlet-castd.service`.
pub fn transient_run_args(prefix: &str) -> Vec<String> {
    let mut args: Vec<String> = [
        "--quiet",
        "--collect",
        "--service-type=exec",
        "--description=Gizlet screen casting daemon",
        "--property=Nice=10",
        "--property=Restart=on-failure",
        "--property=RestartSec=2",
        "--property=TimeoutStopSec=5",
        "--property=SyslogIdentifier=gizlet-castd",
        "--expand-environment=no",
    ]
    .map(String::from)
    .to_vec();
    if cfg!(feature = "gizlet-os") {
        args.push("--property=After=gizlet-data.service".into());
        args.push("--property=Requires=gizlet-data.service".into());
    }
    args.push(format!("--unit={UNIT}"));
    args.push(format!("--setenv=GIZLET_PREFIX={prefix}"));
    args.extend([
        "/usr/lib/gizlet/launcher-release".into(),
        "start".into(),
        "--castd".into(),
    ]);
    args
}

/// Ensures `gizlet-castd` is running under systemd (via `gizlet-castd.service`
/// when present on the card, or via `systemd-run` fallback on older cards).
pub fn ensure_running(prefix: &Path) -> Result<(), String> {
    if send_request_once(prefix, &CastRequest::Status, Duration::from_millis(400)).is_ok() {
        return Ok(());
    }
    if !Path::new("/run/systemd/system").is_dir() {
        return Err("screen casting daemon requires Gizlet OS (systemd)".into());
    }
    use std::process::{Command, Stdio};
    if Path::new(UNIT_FILE).is_file() {
        let mut start_cmd = Command::new("systemctl");
        start_cmd.args(["start", UNIT]);
        let out = crate::process::isolate_child(&mut start_cmd)
            .output()
            .map_err(|e| format!("cannot start {UNIT}: {e}"))?;
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
        }
    } else {
        let mut reset_cmd = Command::new("systemctl");
        reset_cmd.args(["reset-failed", UNIT]).stderr(Stdio::null());
        let _ = crate::process::isolate_child(&mut reset_cmd).status();
        let prefix_str = crate::services::unit_safe(prefix)
            .ok_or_else(|| format!("{} cannot be passed to systemd", prefix.display()))?;
        let mut run_cmd = Command::new("systemd-run");
        run_cmd.args(transient_run_args(prefix_str));
        let out = crate::process::isolate_child(&mut run_cmd)
            .output()
            .map_err(|e| format!("cannot run systemd-run for {UNIT}: {e}"))?;
        if !out.status.success() {
            let mut active_cmd = Command::new("systemctl");
            active_cmd.args(["is-active", "--quiet", UNIT]);
            let active = crate::process::isolate_child(&mut active_cmd)
                .status()
                .is_ok_and(|s| s.success());
            if !active {
                return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
            }
        }
    }

    let deadline = Instant::now() + Duration::from_secs(4);
    while Instant::now() < deadline {
        if send_request_once(prefix, &CastRequest::Status, Duration::from_millis(300)).is_ok() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(80));
    }
    Err("gizlet-castd did not open /run/gizlet/cast.sock in time".into())
}

/// Sends one JSON-line request to `gizlet-castd`, starting it on demand if needed.
pub fn request(prefix: &Path, req: &CastRequest, timeout: Duration) -> Result<CastResponse, String> {
    if let Ok(resp) = send_request_once(prefix, req, timeout) {
        return Ok(resp);
    }
    ensure_running(prefix)?;
    send_request_once(prefix, req, timeout)
}

#[cfg(unix)]
pub fn send_request_once(prefix: &Path, req: &CastRequest, timeout: Duration) -> Result<CastResponse, String> {
    use std::os::unix::net::UnixStream;
    let sock = socket_path(prefix);
    let mut stream = UnixStream::connect(&sock).map_err(|e| format!("cannot connect to {}: {e}", sock.display()))?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let mut line = serde_json::to_vec(req).map_err(|e| e.to_string())?;
    line.push(b'\n');
    stream.write_all(&line).map_err(|e| format!("castd write failed: {e}"))?;
    let mut reader = BufReader::new(stream);
    let mut resp_line = String::new();
    reader.read_line(&mut resp_line).map_err(|e| format!("castd read failed: {e}"))?;
    if resp_line.is_empty() {
        return Err("castd closed connection".into());
    }
    serde_json::from_str(&resp_line).map_err(|e| format!("invalid castd response: {e}"))
}

#[cfg(not(unix))]
pub fn send_request_once(_prefix: &Path, _req: &CastRequest, _timeout: Duration) -> Result<CastResponse, String> {
    Err("screen casting requires Unix sockets".into())
}

pub(crate) fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub(crate) fn hex_decode(hex: &str) -> Option<Vec<u8>> {
    if hex.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(hex.len() / 2);
    for pair in hex.as_bytes().chunks_exact(2) {
        let s = std::str::from_utf8(pair).ok()?;
        out.push(u8::from_str_radix(s, 16).ok()?);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_and_pairings_persist_atomically() {
        let dir = std::env::temp_dir().join(format!("gizlet-cast-cfg-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);

        assert_eq!(CastConfig::load(&dir), CastConfig { quality: CastQuality::Smooth, audio_mode: CastAudioMode::TvOnly });
        let cfg = CastConfig { quality: CastQuality::Standard, audio_mode: CastAudioMode::Both };
        cfg.save(&dir).unwrap();
        assert_eq!(CastConfig::load(&dir), cfg);

        let mut store = PairingStore::load(&dir);
        store.insert(
            "16:2B:44:99:AA:2C",
            StoredPairing {
                client_id: "gizlet-1234".into(),
                client_seed_hex: "aa".repeat(32),
                server_ltpk_hex: "bb".repeat(32),
            },
        );
        store.save(&dir).unwrap();
        let reloaded = PairingStore::load(&dir);
        assert_eq!(reloaded.get("16:2b:44:99:aa:2c").unwrap().client_id, "gizlet-1234");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn transient_unit_runs_active_launcher_with_nice_10() {
        let args = transient_run_args("/data");
        assert!(args.contains(&"--unit=gizlet-castd.service".to_string()));
        assert!(args.contains(&"--property=Nice=10".to_string()));
        assert_eq!(&args[args.len() - 3..], ["/usr/lib/gizlet/launcher-release", "start", "--castd"]);
    }

    #[test]
    fn quality_presets_match_verified_r36max2_profiles() {
        assert_eq!(CastQuality::Smooth.dimensions(), (512, 384));
        assert_eq!(CastQuality::Smooth.fps(), 25);
        assert_eq!(CastQuality::Standard.dimensions(), (640, 480));
        assert_eq!(CastQuality::Standard.fps(), 30);
        assert_eq!(CastQuality::Smooth.toggle(), CastQuality::Standard);
    }

    #[test]
    fn legacy_json_deserializes_with_screen_defaults() {
        let legacy_status = r#"{"pid":123,"phase":"casting","device":{"id":"AA:BB","name":"TV","address":"192.168.1.2","port":7000,"protocol":"air_play2"},"audio_active":true}"#;
        let st: CastStatus = serde_json::from_str(legacy_status).unwrap();
        assert_eq!(st.mode, CastMode::Screen);
        assert!(st.is_screen_casting());
        assert!(!st.is_audio_casting());
        let dev = st.device.unwrap();
        assert!(dev.supports_screen);
        assert!(dev.supports_audio);
        assert_eq!(dev.raop_port, None);
        assert_eq!(dev.audio_port(), 7000);

        let legacy_req = r#"{"cmd":"connect","device":{"id":"AA:BB","name":"TV","address":"192.168.1.2","port":7000,"protocol":"air_play1"}}"#;
        let req: CastRequest = serde_json::from_str(legacy_req).unwrap();
        assert!(matches!(req, CastRequest::Connect { mode: CastMode::Screen, .. }));
    }
}
