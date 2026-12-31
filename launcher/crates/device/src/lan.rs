//! Gizlet Virtual LAN client interface for Gizlet OS (`gizlet-lan` daemon).
//!
//! Talks to the privileged `gizlet-lan` daemon over `/run/gizlet/lan.sock` using
//! line-delimited JSON, persists the user's auto-reconnect preference in
//! `<prefix>/device/settings/lan-gateway.json`, and checks whether
//! `/usr/lib/gizlet/gizlet-lan` is present (OTA updates do not modify the
//! read-only rootfs, so older flashed cards may not have the binary yet).

use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Installed path of `gizlet-lan` inside Gizlet OS rootfs.
pub const DEFAULT_BINARY: &str = "/usr/lib/gizlet/gizlet-lan";
/// Default Unix domain socket served by `gizlet-lan.service`.
pub const DEFAULT_SOCKET: &str = "/run/gizlet/lan.sock";
/// Per-IPC call timeout so UI background threads never block indefinitely.
const IPC_TIMEOUT: Duration = Duration::from_secs(12);
/// Short timeout used by `gizlet-castd` when checking if a recorded LAN lease went idle.
const IPC_TIMEOUT_QUICK: Duration = Duration::from_secs(1);
#[cfg(target_os = "linux")]
/// How long to wait for `gizlet-lan.service` to start accepting connections.
const START_WAIT_TIMEOUT: Duration = Duration::from_secs(3);

/// Saved auto-reconnect target under `<prefix>/device/settings/lan-gateway.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedLanGateway {
    pub gateway_id: String,
    #[serde(default)]
    pub gateway_name: String,
    #[serde(default)]
    pub auto_connect: bool,
}

impl SavedLanGateway {
    pub fn path(prefix: &Path) -> PathBuf {
        prefix.join("device/settings/lan-gateway.json")
    }

    pub fn load(prefix: &Path) -> Option<Self> {
        let bytes = std::fs::read(Self::path(prefix)).ok()?;
        let saved: Self = serde_json::from_slice(&bytes).ok()?;
        if saved.gateway_id.trim().is_empty() {
            return None;
        }
        Some(saved)
    }

    pub fn save(&self, prefix: &Path) -> std::io::Result<()> {
        let bytes = serde_json::to_vec_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        gizlet_base::write_atomic(&Self::path(prefix), &bytes)
    }

    pub fn clear(prefix: &Path) {
        let _ = std::fs::remove_file(Self::path(prefix));
    }
}

/// One peer reported by `gizlet-lan` inside the active Virtual LAN.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanPeer {
    /// The peer's address on the LAN; gizlet-lan reports it as `ipv4`.
    #[serde(default, alias = "ipv4")]
    pub ip: String,
    #[serde(default)]
    pub hostname: String,
    #[serde(default)]
    pub user_id: String,
    #[serde(default)]
    pub lan_key: Option<String>,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub rtt_ms: Option<u32>,
    #[serde(default)]
    pub is_host: bool,
    /// `"gateway"` for the computer hosting the LAN, `"member"` otherwise.
    #[serde(default)]
    pub role: String,
}

impl LanPeer {
    /// Whether this peer is the computer hosting the LAN (gizlet-lan marks it `role: "gateway"`).
    pub fn is_gateway(&self) -> bool {
        self.is_host || self.role == "gateway"
    }
}

/// Live status snapshot returned by `gizlet-lan` IPC (`status` / `connect` / `disconnect`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonStatus {
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub gateway_id: Option<String>,
    #[serde(default)]
    pub gateway_name: Option<String>,
    #[serde(default)]
    pub ipv4: Option<String>,
    #[serde(default)]
    pub gw_ipv4: Option<String>,
    #[serde(default)]
    pub shared: bool,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub rtt_ms: Option<u32>,
    #[serde(default)]
    pub tx_bps: u64,
    #[serde(default)]
    pub rx_bps: u64,
    #[serde(default)]
    pub error_code: Option<String>,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub peers: Vec<LanPeer>,
    #[serde(default)]
    pub public_addrs: Vec<String>,
}

/// `gizlet-lan` 0.3.1+ allows inbound TCP 22 (SSH) on shared Gateways.
const MIN_SHARED_SSH_VERSION: (u64, u64, u64) = (0, 3, 1);
/// `gizlet-lan` 0.3.2+ guards loopback DNS, supports `fallback_api_base` canonical
/// mirror failover, and reports structured `error_code` values.
pub const MIN_CONTROL_PLANE_VERSION: (u64, u64, u64) = (0, 3, 2);

fn parse_semver(ver: &str) -> Option<(u64, u64, u64)> {
    let core = ver
        .trim()
        .trim_start_matches('v')
        .split(['-', '+'])
        .next()
        .unwrap_or("");
    let mut parts = core.split('.');
    let parsed = (
        parts.next()?.parse::<u64>().ok()?,
        parts.next()?.parse::<u64>().ok()?,
        parts.next()?.parse::<u64>().ok()?,
    );
    parts.next().is_none().then_some(parsed)
}

impl DaemonStatus {
    pub fn idle() -> Self {
        Self {
            mode: "idle".into(),
            state: "idle".into(),
            ..Self::default()
        }
    }

    pub fn is_connected(&self) -> bool {
        self.mode == "client" && self.state == "connected"
    }

    pub fn is_active(&self) -> bool {
        matches!(self.state.as_str(), "connecting" | "connected" | "reconnecting" | "running")
    }

    /// Parses the daemon's reported semantic version (`MAJOR.MINOR.PATCH`).
    pub fn parsed_version(&self) -> Option<(u64, u64, u64)> {
        self.version.as_deref().and_then(parse_semver)
    }

    /// Whether this `gizlet-lan` daemon also blocks TCP 22 (SSH) on shared Gateways.
    /// `gizlet-lan` 0.3.1+ allows SSH and blocks only plaintext HTTP (TCP 80); older
    /// rootfs images upgraded only via Launcher OTA still run <= 0.3.0.
    pub fn shared_blocks_ssh(&self) -> bool {
        self.parsed_version()
            .is_some_and(|v| v < MIN_SHARED_SSH_VERSION)
    }

    /// Returns the parsed version when this daemon predates [`MIN_CONTROL_PLANE_VERSION`]
    /// (`v0.3.2`: loopback DNS guard, `fallback_api_base` canonical failover, structured
    /// `error_code`). Returns `None` when the daemon is current or its version is unknown.
    pub fn legacy_control_plane_version(&self) -> Option<(u64, u64, u64)> {
        self.parsed_version()
            .filter(|&v| v < MIN_CONTROL_PLANE_VERSION)
    }

    /// Whether this daemon predates [`MIN_CONTROL_PLANE_VERSION`] (`v0.3.2`).
    pub fn is_legacy_control_plane(&self) -> bool {
        self.legacy_control_plane_version().is_some()
    }
}

/// Resolves the `gizlet-lan` binary path (overrideable via `GIZLET_LAN_BIN` for tests/dev).
pub fn binary_path() -> PathBuf {
    std::env::var_os("GIZLET_LAN_BIN")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_BINARY))
}

/// Resolves the `gizlet-lan` IPC Unix socket path (overrideable via `GIZLET_LAN_SOCK`).
pub fn socket_path() -> PathBuf {
    std::env::var_os("GIZLET_LAN_SOCK")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_SOCKET))
}

fn custom_socket_override() -> bool {
    std::env::var_os("GIZLET_LAN_SOCK").is_some_and(|v| !v.is_empty())
}

/// Whether `gizlet-lan` is installed on this system (or a custom socket is configured).
pub fn is_available() -> bool {
    if custom_socket_override() {
        return true;
    }
    binary_path().is_file()
}

fn is_socket_absent(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
    )
}

#[cfg(unix)]
fn probe_socket(sock: &Path) -> std::io::Result<()> {
    use std::os::unix::net::UnixStream;
    UnixStream::connect(sock).map(|_| ())
}

#[cfg(not(unix))]
fn probe_socket(sock: &Path) -> std::io::Result<()> {
    if sock.exists() {
        Ok(())
    } else {
        Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "LAN daemon socket not found",
        ))
    }
}

#[cfg(any(target_os = "linux", test))]
fn ensure_service_started_with<F>(
    sock: &Path,
    custom_sock: bool,
    start_service: F,
    wait_timeout: Duration,
) -> Result<(), String>
where
    F: FnOnce() -> Result<(), String>,
{
    match probe_socket(sock) {
        Ok(()) => return Ok(()),
        Err(e) if is_socket_absent(&e) => {
            if custom_sock {
                return Err(format!("LAN daemon socket is not ready: {e}"));
            }
        }
        Err(e) => return Err(format!("LAN daemon unavailable: {e}")),
    }

    start_service()?;

    let deadline = std::time::Instant::now() + wait_timeout;
    loop {
        match probe_socket(sock) {
            Ok(()) => return Ok(()),
            Err(e) if is_socket_absent(&e) => {
                if std::time::Instant::now() >= deadline {
                    return Err(format!("timed out waiting for {}: {e}", sock.display()));
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => return Err(format!("LAN daemon unavailable: {e}")),
        }
    }
}

/// Starts `gizlet-lan.service` via `systemctl` on Linux when the socket is absent or stale.
#[cfg(target_os = "linux")]
pub fn ensure_service_started() -> Result<(), String> {
    let sock = socket_path();
    ensure_service_started_with(
        &sock,
        custom_socket_override(),
        || {
            let mut cmd = std::process::Command::new("systemctl");
            cmd.args(["start", "gizlet-lan.service"]);
            let out = gizlet_base::process::isolate_child(&mut cmd)
                .output()
                .map_err(|e| format!("systemctl start gizlet-lan: {e}"))?;
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr);
                return Err(format!("gizlet-lan.service failed: {}", stderr.trim()));
            }
            Ok(())
        },
        START_WAIT_TIMEOUT,
    )
}

#[cfg(not(target_os = "linux"))]
pub fn ensure_service_started() -> Result<(), String> {
    let sock = socket_path();
    match probe_socket(&sock) {
        Ok(()) => Ok(()),
        Err(e) if is_socket_absent(&e) => {
            if custom_socket_override() {
                Err(format!("LAN daemon socket is not ready: {e}"))
            } else {
                Err("gizlet-lan daemon is not running".into())
            }
        }
        Err(e) => Err(format!("LAN daemon unavailable: {e}")),
    }
}

/// Stops `gizlet-lan.service` on Linux so idle handhelds consume zero RAM/CPU.
#[cfg(target_os = "linux")]
pub fn stop_service() {
    if !custom_socket_override() {
        let mut cmd = std::process::Command::new("systemctl");
        cmd.args(["stop", "gizlet-lan.service"]);
        let _ = gizlet_base::process::isolate_child(&mut cmd).status();
    }
}

#[cfg(not(target_os = "linux"))]
pub fn stop_service() {}

#[derive(Deserialize)]
struct RawIpcReply {
    ok: bool,
    #[serde(default)]
    error: Option<String>,
    #[serde(flatten)]
    status: DaemonStatus,
}

/// Sends one NDJSON request to `sock` and parses the JSON response.
#[cfg(unix)]
pub fn ipc_call_at(sock: &Path, request: &serde_json::Value) -> Result<DaemonStatus, String> {
    use std::os::unix::net::UnixStream;

    let mut stream = UnixStream::connect(sock).map_err(|e| format!("LAN daemon unavailable: {e}"))?;
    let _ = stream.set_read_timeout(Some(IPC_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IPC_TIMEOUT));

    let mut line = serde_json::to_string(request).map_err(|e| e.to_string())?;
    line.push('\n');
    stream
        .write_all(line.as_bytes())
        .map_err(|e| format!("LAN IPC write failed: {e}"))?;
    stream.flush().map_err(|e| format!("LAN IPC flush failed: {e}"))?;

    let mut reader = BufReader::new(stream);
    let mut reply_line = String::new();
    reader
        .read_line(&mut reply_line)
        .map_err(|e| format!("LAN IPC read failed: {e}"))?;
    if reply_line.trim().is_empty() {
        return Err("LAN daemon closed connection".into());
    }
    let reply: RawIpcReply = serde_json::from_str(&reply_line)
        .map_err(|e| format!("invalid LAN IPC response: {e}"))?;
    if !reply.ok {
        return Err(reply.error.unwrap_or_else(|| "LAN operation failed".into()));
    }
    Ok(reply.status)
}

#[cfg(not(unix))]
pub fn ipc_call_at(_sock: &Path, _request: &serde_json::Value) -> Result<DaemonStatus, String> {
    Err("Unix IPC not supported on this platform".into())
}

/// Queries live daemon status.
///
/// Returns `Ok(DaemonStatus::idle())` when the daemon is not running (`NotFound` /
/// `ConnectionRefused`), and `Err(_)` on transient IPC timeouts, I/O errors, or malformed replies
/// so callers can keep the last known state and retry rather than treating it as disconnected.
#[cfg(unix)]
pub fn query_status_at_timeout(sock: &Path, timeout: Duration) -> Result<DaemonStatus, String> {
    use std::os::unix::net::UnixStream;

    if !sock.exists() {
        return Ok(DaemonStatus::idle());
    }
    let mut stream = match UnixStream::connect(sock) {
        Ok(s) => s,
        Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused) => {
            return Ok(DaemonStatus::idle());
        }
        Err(e) => return Err(format!("LAN daemon unavailable: {e}")),
    };
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));

    stream
        .write_all(b"{\"op\":\"status\"}\n")
        .map_err(|e| format!("LAN IPC write failed: {e}"))?;
    stream.flush().map_err(|e| format!("LAN IPC flush failed: {e}"))?;

    let mut reader = BufReader::new(stream);
    let mut reply_line = String::new();
    reader
        .read_line(&mut reply_line)
        .map_err(|e| format!("LAN IPC read failed: {e}"))?;
    if reply_line.trim().is_empty() {
        return Err("LAN daemon closed connection".into());
    }
    let reply: RawIpcReply = serde_json::from_str(&reply_line)
        .map_err(|e| format!("invalid LAN IPC response: {e}"))?;
    if !reply.ok {
        return Err(reply.error.unwrap_or_else(|| "LAN operation failed".into()));
    }
    Ok(reply.status)
}

#[cfg(unix)]
pub fn query_status_at(sock: &Path) -> Result<DaemonStatus, String> {
    query_status_at_timeout(sock, IPC_TIMEOUT)
}

#[cfg(not(unix))]
pub fn query_status_at_timeout(_sock: &Path, _timeout: Duration) -> Result<DaemonStatus, String> {
    Ok(DaemonStatus::idle())
}

#[cfg(not(unix))]
pub fn query_status_at(_sock: &Path) -> Result<DaemonStatus, String> {
    Ok(DaemonStatus::idle())
}

pub fn query_status() -> Result<DaemonStatus, String> {
    query_status_at(&socket_path())
}

pub fn query_status_quick() -> Result<DaemonStatus, String> {
    query_status_at_timeout(&socket_path(), IPC_TIMEOUT_QUICK)
}

/// Connects to `gateway_id` via `gizlet-lan`, starting `gizlet-lan.service` on demand.
pub fn connect(
    gateway_id: &str,
    api_base: &str,
    fallback_api_base: Option<&str>,
    token: &str,
    hostname: Option<&str>,
    lan_key: Option<&str>,
) -> Result<DaemonStatus, String> {
    ensure_service_started()?;
    let sock = socket_path();
    let mut payload = serde_json::json!({
        "op": "connect",
        "gateway_id": gateway_id,
        "api_base": api_base,
        "token": token,
        "hostname": hostname,
        "lan_key": lan_key,
    });
    if let Some(fb) = fallback_api_base.filter(|s| !s.is_empty()) {
        payload["fallback_api_base"] = serde_json::Value::String(fb.to_string());
    }
    ipc_call_at(&sock, &payload)
}

/// Disconnects from the active Gateway and stops `gizlet-lan.service` to free resources.
pub fn disconnect() -> DaemonStatus {
    let sock = socket_path();
    if sock.exists() {
        let _ = ipc_call_at(&sock, &serde_json::json!({ "op": "disconnect" }));
    }
    stop_service();
    DaemonStatus::idle()
}

/// Clears saved Virtual LAN auto-connect state, scrubs credentials from any running daemon,
/// disconnects, stops `gizlet-lan.service`, and releases the Virtual LAN Wi-Fi power-save lease.
/// Invoked from shared account-removal paths (`Store::detach_session`, `Store::forget`, sign-in
/// replacement, and Launcher sign-out).
pub fn reset_account_at_with_backend(
    prefix: &Path,
    sock: &Path,
    run_dir: &Path,
    backend: &dyn crate::wifi_power_save::Backend,
) -> crate::wifi_power_save::State {
    SavedLanGateway::clear(prefix);
    if sock.exists() {
        let _ = ipc_call_at(sock, &serde_json::json!({ "op": "auth_clear" }));
        let _ = ipc_call_at(sock, &serde_json::json!({ "op": "disconnect" }));
    }
    stop_service();
    crate::wifi_power_save::release_at(
        prefix,
        run_dir,
        crate::wifi_power_save::LeaseReason::Lan,
        backend,
    )
}

pub fn reset_account_at(prefix: &Path, sock: &Path) {
    let run_dir = crate::wifi_power_save::default_run_dir(prefix);
    reset_account_at_with_backend(
        prefix,
        sock,
        &run_dir,
        &crate::wifi_power_save::SystemBackend,
    );
}

pub fn reset_account(prefix: &Path) {
    reset_account_at(prefix, &socket_path());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_gateway_roundtrip() {
        let dir = std::env::temp_dir().join(format!("gizlet-lan-saved-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(SavedLanGateway::load(&dir), None);

        let saved = SavedLanGateway {
            gateway_id: "gw_123".into(),
            gateway_name: "Weekend".into(),
            auto_connect: true,
        };
        saved.save(&dir).unwrap();
        assert_eq!(SavedLanGateway::load(&dir), Some(saved));

        SavedLanGateway::clear(&dir);
        assert_eq!(SavedLanGateway::load(&dir), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_gizlet_lan_status_peers() {
        // What gizlet-lan 0.3 reports for a handheld connected to a desktop hosting 10.199.2.0/24.
        let raw = serde_json::json!({
            "ok": true,
            "version": "0.3.0",
            "signed_in": true,
            "mode": "client",
            "state": "connected",
            "gateway_id": "gw_abc",
            "gateway_name": "Club",
            "ipv4": "10.199.2.4/24",
            "gw_ipv4": "10.199.2.1",
            "mtu": 1150,
            "shared": true,
            "path": "lan",
            "rtt_ms": 3,
            "tx_bps": 0,
            "rx_bps": 0,
            "public_addrs": ["198.51.100.77:54321"],
            "peers": [
                { "user_id": "u_owner", "handle": "", "hostname": "Desk", "ipv4": "10.199.2.1",
                  "client": "gateway", "role": "gateway", "path": "local", "rtt_ms": 0, "tx_bps": 0, "rx_bps": 0 },
                { "user_id": "u_me", "handle": "me", "hostname": "r36s", "ipv4": "10.199.2.4",
                  "client": "gizlet-os", "role": "member", "lan_key": "a".repeat(64), "path": "lan", "tx_bps": 0, "rx_bps": 0 }
            ]
        });
        let reply: RawIpcReply = serde_json::from_value(raw).unwrap();
        assert!(reply.ok);
        let status = reply.status;
        assert!(status.is_connected());
        assert_eq!(status.version.as_deref(), Some("0.3.0"));
        assert!(status.shared_blocks_ssh());
        assert_eq!(status.gw_ipv4.as_deref(), Some("10.199.2.1"));
        assert_eq!(status.public_addrs, vec!["198.51.100.77:54321"]);
        assert_eq!(status.peers.len(), 2);
        assert_eq!(status.peers[0].ip, "10.199.2.1");
        assert!(status.peers[0].is_gateway());
        assert_eq!(status.peers[1].ip, "10.199.2.4");
        assert!(!status.peers[1].is_gateway());

        let mut v031 = status.clone();
        v031.version = Some("0.3.1".into());
        assert!(!v031.shared_blocks_ssh());
        assert!(v031.is_legacy_control_plane());
        assert_eq!(v031.legacy_control_plane_version(), Some((0, 3, 1)));

        let mut v031_prefixed = status.clone();
        v031_prefixed.version = Some(" v0.3.1-rc.1 ".into());
        assert!(v031_prefixed.is_legacy_control_plane());
        assert_eq!(v031_prefixed.legacy_control_plane_version(), Some((0, 3, 1)));

        let mut v032 = status.clone();
        v032.version = Some("0.3.2".into());
        assert!(!v032.shared_blocks_ssh());
        assert!(!v032.is_legacy_control_plane());
        assert_eq!(v032.legacy_control_plane_version(), None);

        let mut v032_dev = status.clone();
        v032_dev.version = Some("0.3.2-dev.1".into());
        assert!(!v032_dev.is_legacy_control_plane());

        let mut v040 = status.clone();
        v040.version = Some("0.4.0".into());
        assert!(!v040.shared_blocks_ssh());
        assert!(!v040.is_legacy_control_plane());

        let mut v021 = status.clone();
        v021.version = Some("0.2.1".into());
        assert!(v021.shared_blocks_ssh());
        assert!(v021.is_legacy_control_plane());

        let mut bad = status.clone();
        bad.version = Some("0.3".into());
        assert!(!bad.shared_blocks_ssh());
        assert!(!bad.is_legacy_control_plane());
        bad.version = Some("0.3.1.0".into());
        assert!(!bad.is_legacy_control_plane());
        bad.version = Some("not-a-version".into());
        assert!(!bad.is_legacy_control_plane());

        let mut none = status;
        none.version = None;
        assert!(!none.shared_blocks_ssh());
        assert!(!none.is_legacy_control_plane());

        let err_raw = serde_json::json!({
            "ok": true,
            "version": "0.3.2",
            "mode": "client",
            "state": "reconnecting",
            "gateway_id": "gw_abc",
            "error_code": "control_plane_dns_loopback",
            "last_error": "control plane DNS blocked (loopback): gizlet.cc -> 127.0.0.1"
        });
        let err_reply: RawIpcReply = serde_json::from_value(err_raw).unwrap();
        assert_eq!(
            err_reply.status.error_code.as_deref(),
            Some("control_plane_dns_loopback")
        );
        assert!(
            err_reply
                .status
                .last_error
                .as_deref()
                .is_some_and(|e| e.contains("127.0.0.1"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn ipc_client_talks_to_mock_unix_socket() {
        use std::os::unix::net::UnixListener;

        let dir = std::env::temp_dir().join(format!("gizlet-lan-ipc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("lan.sock");

        let listener = UnixListener::bind(&sock).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            reader.read_line(&mut line).unwrap();
            let req: serde_json::Value = serde_json::from_str(&line).unwrap();
            assert_eq!(req["op"], "connect");
            assert_eq!(req["gateway_id"], "gw_abc");
            assert_eq!(req["lan_key"], "spki-hex-123");
            let resp = serde_json::json!({
                "ok": true,
                "mode": "client",
                "state": "connected",
                "gateway_id": "gw_abc",
                "gateway_name": "Club",
                "ipv4": "10.199.0.4",
                "gw_ipv4": "10.199.0.1",
                "shared": true,
                "path": "direct",
                "rtt_ms": 14,
                "peers": [{ "ip": "10.199.0.1", "hostname": "mac-mini", "is_host": true }]
            });
            writeln!(stream, "{resp}").unwrap();
            stream.flush().unwrap();
        });

        let status = ipc_call_at(
            &sock,
            &serde_json::json!({
                "op": "connect",
                "gateway_id": "gw_abc",
                "api_base": "https://gizlet.io",
                "token": "tok",
                "lan_key": "spki-hex-123"
            }),
        )
        .unwrap();
        server.join().unwrap();

        assert!(status.is_connected());
        assert_eq!(status.ipv4.as_deref(), Some("10.199.0.4"));
        assert!(status.shared);
        assert_eq!(status.rtt_ms, Some(14));
        assert_eq!(status.peers.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn query_status_propagates_transient_errors_and_reset_clears_state() {
        use std::os::unix::net::UnixListener;

        let dir = std::env::temp_dir().join(format!("gizlet-lan-err-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("lan.sock");

        // Missing socket means daemon stopped -> Ok(idle).
        assert_eq!(query_status_at(&sock).unwrap(), DaemonStatus::idle());

        // Malformed IPC reply -> Err (not silently collapsed to idle).
        let listener = UnixListener::bind(&sock).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let _ = reader.read_line(&mut line);
            let _ = writeln!(stream, "not-json");
            let _ = stream.flush();

            // Then handle reset_account_at: auth_clear + disconnect.
            let mut ops = Vec::new();
            for _ in 0..2 {
                let (mut s, _) = listener.accept().unwrap();
                let mut l = String::new();
                let mut r = BufReader::new(s.try_clone().unwrap());
                r.read_line(&mut l).unwrap();
                let req: serde_json::Value = serde_json::from_str(&l).unwrap();
                ops.push(req["op"].as_str().unwrap_or("").to_string());
                let _ = writeln!(s, "{{\"ok\":true,\"mode\":\"idle\",\"state\":\"idle\"}}");
                let _ = s.flush();
            }
            ops
        });

        assert!(query_status_at(&sock).is_err());

        SavedLanGateway {
            gateway_id: "gw_1".into(),
            gateway_name: "Club".into(),
            auto_connect: true,
        }
        .save(&dir)
        .unwrap();
        let run_dir = dir.join("run");
        struct NoopBackend;
        impl crate::wifi_power_save::Backend for NoopBackend {
            fn apply(&self, _enabled: bool) -> crate::wifi_power_save::ApplyOutcome {
                crate::wifi_power_save::ApplyOutcome::Applied
            }
        }
        crate::wifi_power_save::acquire_at(
            &dir,
            &run_dir,
            crate::wifi_power_save::LeaseReason::Lan,
            None,
            &NoopBackend,
        );
        let ps = reset_account_at_with_backend(&dir, &sock, &run_dir, &NoopBackend);
        assert_eq!(SavedLanGateway::load(&dir), None);
        assert!(!ps.lan_active(), "reset_account must release the LAN Wi-Fi power-save lease");
        assert!(ps.effective);
        assert_eq!(server.join().unwrap(), vec!["auth_clear", "disconnect"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn ensure_service_started_probes_live_and_stale_sockets() {
        use std::os::unix::net::UnixListener;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;

        let dir = std::env::temp_dir().join(format!("gizlet-lan-probe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("lan.sock");

        // 1. Live socket: returns Ok immediately without invoking start_service.
        let listener = UnixListener::bind(&sock).unwrap();
        let started = AtomicBool::new(false);
        ensure_service_started_with(
            &sock,
            false,
            || {
                started.store(true, Ordering::SeqCst);
                Ok(())
            },
            Duration::from_secs(1),
        )
        .unwrap();
        assert!(!started.load(Ordering::SeqCst));
        drop(listener);

        // Dead socket file remains on disk (simulates gizlet-lan exiting without unlink).
        assert!(sock.exists());
        assert_eq!(query_status_at(&sock).unwrap(), DaemonStatus::idle());

        // 2. Explicit GIZLET_LAN_SOCK override on dead socket returns error without starting service.
        let started = AtomicBool::new(false);
        let err = ensure_service_started_with(
            &sock,
            true,
            || {
                started.store(true, Ordering::SeqCst);
                Ok(())
            },
            Duration::from_secs(1),
        )
        .unwrap_err();
        assert!(!started.load(Ordering::SeqCst));
        assert!(err.starts_with("LAN daemon socket is not ready:"), "{err}");

        // 3. Stale socket without override: starts service and waits until socket is connectable.
        let started = Arc::new(AtomicBool::new(false));
        let bound = Arc::new(AtomicBool::new(false));
        let sock_bg = sock.clone();
        let bound_bg = Arc::clone(&bound);
        let started_bg = Arc::clone(&started);
        let mut handle = None;
        ensure_service_started_with(
            &sock,
            false,
            || {
                started_bg.store(true, Ordering::SeqCst);
                handle = Some(std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(150));
                    let _ = std::fs::remove_file(&sock_bg);
                    bound_bg.store(true, Ordering::SeqCst);
                    let listener = UnixListener::bind(&sock_bg).unwrap();
                    let _ = listener.accept();
                }));
                Ok(())
            },
            Duration::from_secs(3),
        )
        .unwrap();
        assert!(started.load(Ordering::SeqCst));
        assert!(bound.load(Ordering::SeqCst));
        handle.unwrap().join().unwrap();
        let _ = std::fs::remove_file(&sock);

        // 4. Missing socket without override: starts service and times out if socket never appears.
        let started = AtomicBool::new(false);
        let err = ensure_service_started_with(
            &sock,
            false,
            || {
                started.store(true, Ordering::SeqCst);
                Ok(())
            },
            Duration::from_millis(150),
        )
        .unwrap_err();
        assert!(started.load(Ordering::SeqCst));
        assert!(err.contains("timed out waiting for"), "{err}");

        // 5. Stale socket that stays unconnectable past timeout still errors cleanly.
        let listener = UnixListener::bind(&sock).unwrap();
        drop(listener);
        assert!(sock.exists());
        let err = ensure_service_started_with(
            &sock,
            false,
            || Ok(()),
            Duration::from_millis(150),
        )
        .unwrap_err();
        assert!(err.contains("timed out waiting for"), "{err}");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
