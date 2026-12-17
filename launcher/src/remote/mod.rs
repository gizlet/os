//! Remote Connection: Wi-Fi Access, a web page and an API on the local
//! network for the handheld's own account. From a computer or phone it
//! reaches the whole filesystem, installs and removes programs, controls
//! services, updates the Launcher and the runtime, restarts, and follows the
//! system log.
//!
//! Only the Gizlet account the handheld is signed in to may use it: a
//! browser confirms on gizlet.io, and the macOS and Windows Launchers with
//! the account they are signed in to ([`lan`]). While the handheld is signed
//! out nothing listens. Signed in, it is on unless switched off in Settings
//! → Remote Connection, next to SSH; the switch belongs to the device and
//! stays as it is across reboots.
//!
//! The service is `gizlet remote serve`, run as root as the transient unit
//! [`UNIT`], which the switch, `gizlet service boot` and the Launcher start
//! with `systemd-run` while the handheld is signed in and the switch is on,
//! so it updates with the Launcher release. On a computer the Launcher runs
//! it as a child process. It serves computers over HTTPS on port 443, with
//! the handheld's LAN key, and browsers over HTTP on port 80 once Browser
//! Access is switched on too: a browser cannot check the LAN key, so on a
//! network someone else controls its traffic could be changed.
//!
//! | Path | Holds |
//! | --- | --- |
//! | `<prefix>/device/settings/remote.json` | The switch (`{"enabled": true}`); on Gizlet OS on until switched off, on a computer off until switched on. `"browsers": true` lets browsers sign in too, over plain HTTP; off until switched on |
//! | `<prefix>/device/store/lan-key` | The LAN key and its certificate, while signed in ([`lan::Identity`]) |
//! | `/run/gizlet/remote.json` | Where the running service listens: `{"port": 80, "tls_port": 443, "pid": 1234}` |
//! | `/run/gizlet/remote-notice.json` | What the page last installed, updated or removed, who connected, or that the account was signed out on gizlet.io, for the Launcher to tell |
//! | `/run/gizlet/remote-clients.json` | The computers and browsers connected now ([`lan::ClientInfo`]) |
//! | `/run/gizlet/remote-disconnect/<id>` | A client the Launcher disconnects; the service ends its session and deletes the file |
//! | `/run/systemd/dnssd/gizlet.dnssd` | `_gizlet._tcp` on port 443, announced by systemd-resolved while the service runs |
//! | `<prefix>/device/remote-uploads/` | Packages and images uploaded to install, deleted once used |

#[cfg(unix)]
pub mod awake;
#[cfg(unix)]
pub mod fs;
#[cfg(unix)]
mod http;
pub mod lan;
#[cfg(unix)]
mod logs;
#[cfg(unix)]
mod programs;
#[cfg(unix)]
mod system;
#[cfg(unix)]
mod upload;
#[cfg(unix)]
pub(crate) mod zip;

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// The service's unit on Gizlet OS.
pub const UNIT: &str = "gizlet-remote.service";
/// Where the TF2 card is mounted unless the disk settings say otherwise.
const TF2: &str = "/media/tf2";

/// Whether Wi-Fi Access is on, and whether browsers may sign in: one pair
/// of switches for the whole handheld.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteSettings {
    #[serde(default = "on_by_default")]
    pub enabled: bool,
    /// Browser Access: browsers connect over plain HTTP, so they may sign in
    /// only once someone switches this on.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub browsers: bool,
}

/// On Gizlet OS, Wi-Fi Access is on once the handheld is signed in, until
/// switched off; a computer serves only once switched on.
fn on_by_default() -> bool {
    cfg!(feature = "gizlet-os")
}

impl Default for RemoteSettings {
    fn default() -> RemoteSettings {
        RemoteSettings { enabled: on_by_default(), browsers: false }
    }
}

impl RemoteSettings {
    pub fn path(prefix: &Path) -> PathBuf {
        prefix.join("device/settings/remote.json")
    }

    /// The saved switch, or the default when there is none or it cannot be read.
    pub fn load(prefix: &Path) -> RemoteSettings {
        std::fs::read(Self::path(prefix)).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
    }

    pub fn save(&self, prefix: &Path) -> std::io::Result<()> {
        crate::write_atomic(&Self::path(prefix), &serde_json::to_vec(self)?)
    }
}

/// Where the service says how to reach it: `/run/gizlet` on Gizlet OS, so
/// nothing outlives a reboot; `<prefix>/run` on a computer.
pub fn run_dir(prefix: &Path) -> PathBuf {
    if cfg!(feature = "gizlet-os") { PathBuf::from("/run/gizlet") } else { prefix.join("run") }
}

/// Where packages and images go on their way to being installed.
pub fn uploads_dir(prefix: &Path) -> PathBuf {
    prefix.join("device/remote-uploads")
}

/// The running service: its ports and process.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    /// HTTP, for browsers.
    pub port: u16,
    /// HTTPS with the LAN key, for computers.
    #[serde(default)]
    pub tls_port: Option<u16>,
    pub pid: u32,
}

impl Status {
    pub fn path(prefix: &Path) -> PathBuf {
        run_dir(prefix).join("remote.json")
    }

    /// The service that runs now, if one does.
    pub fn read(prefix: &Path) -> Option<Status> {
        let status: Status = std::fs::read(Self::path(prefix)).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok())?;
        alive(status.pid).then_some(status)
    }

    /// `http://HOST`, with the port unless it is 80; an IPv6 address in brackets.
    pub fn url(&self, host: &str) -> String {
        let host = if host.parse::<std::net::Ipv6Addr>().is_ok() { format!("[{host}]") } else { host.to_string() };
        if self.port == 80 { format!("http://{host}") } else { format!("http://{host}:{}", self.port) }
    }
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

/// What the page last did to the programs or the system, for the Launcher to
/// tell in a toast. `seq` changes with each.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notice {
    pub seq: u64,
    pub event: NoticeEvent,
    /// The program's name, or the version installed.
    pub name: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeEvent {
    Installed,
    Updated,
    Uninstalled,
    Runtime,
    Launcher,
    /// A computer or browser connected; `name` is how the handheld lists it.
    Connected,
    /// gizlet.io no longer knows the handheld's session: it signed out, and Wi-Fi Access stopped.
    SignedOut,
}

impl Notice {
    pub fn path(prefix: &Path) -> PathBuf {
        run_dir(prefix).join("remote-notice.json")
    }

    pub fn read(prefix: &Path) -> Option<Notice> {
        std::fs::read(Self::path(prefix)).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok())
    }
}

/// `systemd-run`'s arguments that start the service as the transient unit
/// [`UNIT`], for the CLI at `cli` and the data root `prefix`.
pub fn run_args(cli: &str, prefix: &str) -> Vec<String> {
    let mut args: Vec<String> = [
        "--quiet",
        "--collect",
        "--service-type=exec",
        "--description=Gizlet Remote Connection",
        "--property=Restart=on-failure",
        "--property=RestartSec=2",
        "--property=TimeoutStopSec=10",
        "--property=SyslogIdentifier=gizlet-remote",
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
    args.extend([cli.to_string(), "remote".into(), "serve".into()]);
    args
}

fn systemd() -> Result<(), String> {
    if Path::new("/run/systemd/system").is_dir() { Ok(()) } else { Err("Remote Connection runs under systemd, as on Gizlet OS".into()) }
}

fn active() -> bool {
    let mut cmd = std::process::Command::new("systemctl");
    cmd.args(["is-active", "--quiet", UNIT]);
    crate::process::isolate_child(&mut cmd).status().is_ok_and(|s| s.success())
}

/// The handheld's Store, whose account Wi-Fi Access belongs to.
pub fn store(prefix: &Path) -> crate::store::Store {
    crate::store::Store::new(&crate::apps::Library::new(prefix.to_path_buf()))
}

/// Whether the handheld is signed in to a Gizlet account.
pub fn signed_in(prefix: &Path) -> bool {
    store(prefix).account().is_some()
}

/// Whether the service should run: signed in, and the switch on.
pub fn allowed(prefix: &Path) -> bool {
    RemoteSettings::load(prefix).enabled && signed_in(prefix)
}

/// Starts the service if the handheld is signed in, the switch is on and it
/// is not running: at boot from `gizlet service boot`, after a sign-in, and
/// when the Launcher starts, so a Launcher an update just selected runs the
/// page it brings.
pub fn ensure_running(prefix: &Path) -> Result<(), String> {
    use std::process::{Command, Stdio};
    if !allowed(prefix) {
        return Ok(());
    }
    systemd()?;
    if active() {
        return Ok(());
    }
    // A unit that failed for good is replaced.
    let mut reset_cmd = Command::new("systemctl");
    reset_cmd.args(["reset-failed", UNIT]).stderr(Stdio::null());
    let _ = crate::process::isolate_child(&mut reset_cmd).status();
    let cli = crate::services::cli_path()?;
    let cli = crate::services::unit_safe(&cli).ok_or_else(|| format!("{} cannot be passed to systemd", cli.display()))?;
    let prefix = crate::services::unit_safe(prefix).ok_or_else(|| format!("{} cannot be passed to systemd", prefix.display()))?;
    let mut run_cmd = Command::new("systemd-run");
    run_cmd.args(run_args(cli, prefix));
    let out = crate::process::isolate_child(&mut run_cmd).output().map_err(|e| format!("cannot run systemd-run: {e}"))?;
    if out.status.success() || active() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// Stops the service; the switch stays as it is.
pub fn stop() -> Result<(), String> {
    systemd()?;
    let mut cmd = std::process::Command::new("systemctl");
    cmd.args(["stop", UNIT]);
    let out = crate::process::isolate_child(&mut cmd).output().map_err(|e| format!("cannot run systemctl: {e}"))?;
    if out.status.success() || !active() { Ok(()) } else { Err(String::from_utf8_lossy(&out.stderr).trim().to_string()) }
}

/// Saves the switch, then starts or stops the service under systemd. A
/// service that starts tells gizlet.io it is on; turned off, the handheld
/// tells gizlet.io here, so computers show it as off.
pub fn set_enabled(prefix: &Path, enabled: bool) -> Result<(), String> {
    RemoteSettings { enabled, ..RemoteSettings::load(prefix) }.save(prefix).map_err(|e| format!("{}: {e}", RemoteSettings::path(prefix).display()))?;
    if enabled {
        ensure_running(prefix)
    } else {
        let stopped = stop();
        store(prefix).report_device();
        stopped
    }
}

/// Switches Browser Access; the service follows within two seconds, ending
/// the browsers' sessions when it goes off.
pub fn set_browsers(prefix: &Path, browsers: bool) -> Result<(), String> {
    RemoteSettings { browsers, ..RemoteSettings::load(prefix) }.save(prefix).map_err(|e| format!("{}: {e}", RemoteSettings::path(prefix).display()))
}

/// What the handheld tells gizlet.io about Wi-Fi Access (`lan` in
/// `PUT /api/v1/me/device`): its LAN key, made now if it has none, its name,
/// its addresses and whether the switch is on. None when its name cannot be
/// reported or no key can be made.
pub fn lan_report(prefix: &Path) -> Option<LanReport> {
    let host = lan_host();
    if !lan::valid_host(&host) {
        return None;
    }
    let identity = match lan::Identity::ensure(prefix, &host) {
        Ok(identity) => identity,
        Err(error) => {
            eprintln!("gizlet remote: {error}");
            return None;
        }
    };
    Some(LanReport { key: identity.key(), host, addresses: lan_addresses(), access: RemoteSettings::load(prefix).enabled })
}

/// The name the handheld reports, as mDNS announces it: its hostname, without
/// the `.local` a Mac's has.
pub fn lan_host() -> String {
    let host = crate::machine::hostname();
    let host = host.trim();
    host.strip_suffix(".local").unwrap_or(host).to_string()
}

/// `lan` of `PUT /api/v1/me/device`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LanReport {
    pub key: String,
    pub host: String,
    pub addresses: Vec<String>,
    pub access: bool,
}

/// The addresses computers may reach the handheld at: each Wi-Fi and
/// Ethernet connection's IPv4 and global IPv6 addresses, at most 8.
pub fn lan_addresses() -> Vec<String> {
    let mut out = Vec::new();
    for link in crate::network::links() {
        if matches!(link.kind, crate::network::Kind::Cellular) {
            continue;
        }
        for ip in link.addresses {
            let usable = match ip {
                std::net::IpAddr::V4(ip) => !ip.is_loopback() && !ip.is_link_local() && !ip.is_unspecified(),
                std::net::IpAddr::V6(ip) => !ip.is_loopback() && !ip.is_unspecified() && ip.segments()[0] & 0xffc0 != 0xfe80,
            };
            let ip = ip.to_string();
            if usable && !out.contains(&ip) {
                out.push(ip);
            }
        }
    }
    // IPv4 first: it is what most networks route between devices.
    out.sort_by_key(|ip| ip.contains(':'));
    out.truncate(8);
    out
}

/// The computers and browsers connected now, most recently used first.
pub fn clients(prefix: &Path) -> Vec<lan::ClientInfo> {
    #[derive(Deserialize)]
    struct Listed {
        clients: Vec<lan::ClientInfo>,
    }
    if Status::read(prefix).is_none() {
        return Vec::new();
    }
    std::fs::read(clients_path(prefix)).ok().and_then(|b| serde_json::from_slice::<Listed>(&b).ok()).map(|l| l.clients).unwrap_or_default()
}

pub fn clients_path(prefix: &Path) -> PathBuf {
    run_dir(prefix).join("remote-clients.json")
}

pub fn disconnect_dir(prefix: &Path) -> PathBuf {
    run_dir(prefix).join("remote-disconnect")
}

/// Asks the service to end a client's session; it does within a few seconds.
pub fn disconnect(prefix: &Path, id: &str) -> Result<(), String> {
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("{id:?} is not a client"));
    }
    let dir = disconnect_dir(prefix);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    std::fs::write(dir.join(id), b"").map_err(|e| format!("{}: {e}", dir.display()))
}

/// Where systemd-resolved reads the service it announces by mDNS.
pub const DNSSD: &str = "/run/systemd/dnssd/gizlet.dnssd";

/// The DNS-SD service for computers to find the handheld by: the handheld's
/// name, `_gizlet._tcp` on `port`, and the start of its key.
pub fn dnssd(port: u16, key: &str) -> String {
    let short = &key[..key.len().min(16)];
    format!("[Service]\nName=%H\nType=_gizlet._tcp\nPort={port}\nTxtText=v=1 k={short}\n")
}

/// On a computer: stops the page a Launcher runs there, and waits until it has gone.
pub fn stop_local(prefix: &Path) {
    #[cfg(unix)]
    if let Some(status) = Status::read(prefix) {
        unsafe { libc::kill(status.pid as libc::pid_t, libc::SIGTERM) };
        for _ in 0..50 {
            if Status::read(prefix).is_none() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
    #[cfg(not(unix))]
    let _ = prefix;
}

/// The addresses the page is reached at: `http://ADDRESS[:PORT]` for each
/// Wi-Fi and Ethernet connection's IPv4 address (IPv6 where a network has
/// none), then `http://NAME.local[:PORT]`.
pub fn urls(status: &Status, hostname: &str) -> (Vec<String>, Option<String>) {
    let (mut v4, mut v6) = (Vec::new(), Vec::new());
    for link in crate::network::links() {
        if matches!(link.kind, crate::network::Kind::Cellular) {
            continue;
        }
        for ip in link.addresses {
            match ip {
                std::net::IpAddr::V4(ip) if !ip.is_loopback() => v4.push(status.url(&ip.to_string())),
                std::net::IpAddr::V6(ip) if !ip.is_loopback() && ip.segments()[0] & 0xffc0 != 0xfe80 => v6.push(status.url(&ip.to_string())),
                _ => {}
            }
        }
    }
    let name = hostname.to_ascii_lowercase();
    let local = (!name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')).then(|| status.url(&format!("{name}.local")));
    (if v4.is_empty() { v6 } else { v4 }, local)
}

/// Where the TF2 card is mounted: `/media/tf2`, or where the disk settings
/// put it; None when the settings mount nothing there.
pub fn tf2_mount(prefix: &Path) -> Option<PathBuf> {
    let settings = prefix.join("device/settings");
    let config = ["r36-disks.conf", "r36s-disks.conf"].iter().map(|name| settings.join(name)).find(|path| path.exists());
    let Some(config) = config else { return Some(PathBuf::from(TF2)) };
    let Ok(text) = std::fs::read_to_string(&config) else { return Some(PathBuf::from(TF2)) };
    let (mut tf2, mut emmc) = (TF2.to_string(), "/media/emmc".to_string());
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else { continue };
        if key != "tf2" && key != "emmc" {
            continue;
        }
        let name = value.strip_prefix("/media/")?;
        if name.is_empty() || name.starts_with('.') || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
            return None;
        }
        if key == "tf2" { tf2 = value.to_string() } else { emmc = value.to_string() }
    }
    (tf2 != emmc).then(|| PathBuf::from(tf2))
}

/// `gizlet remote serve`: serves until SIGTERM, then deletes unfinished uploads.
pub fn serve(prefix: PathBuf) -> Result<(), String> {
    #[cfg(unix)]
    return http::serve(prefix);
    #[cfg(not(unix))]
    {
        let _ = prefix;
        Err("Remote Connection runs on Gizlet OS, Linux and macOS".into())
    }
}

#[cfg_attr(not(unix), allow(dead_code))]
/// `bytes` random bytes from the system.
fn random(bytes: usize) -> Vec<u8> {
    use std::io::Read;
    let mut out = vec![0u8; bytes];
    std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut out)).expect("/dev/urandom");
    out
}

#[cfg_attr(not(unix), allow(dead_code))]
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("gizlet-remote-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn the_switch_is_on_on_gizlet_os_until_saved_off() {
        let prefix = temp("switch");
        let default = cfg!(feature = "gizlet-os");
        assert_eq!(RemoteSettings::load(&prefix).enabled, default);
        RemoteSettings { enabled: !default, browsers: false }.save(&prefix).unwrap();
        assert_eq!(RemoteSettings::load(&prefix).enabled, !default);
        assert_eq!(std::fs::read_to_string(RemoteSettings::path(&prefix)).unwrap(), format!(r#"{{"enabled":{}}}"#, !default));
        // Browser Access is off until switched on, and switching keeps the other switch.
        assert!(!RemoteSettings::load(&prefix).browsers);
        set_browsers(&prefix, true).unwrap();
        assert_eq!(RemoteSettings::load(&prefix), RemoteSettings { enabled: !default, browsers: true });
        set_browsers(&prefix, false).unwrap();
        assert_eq!(std::fs::read_to_string(RemoteSettings::path(&prefix)).unwrap(), format!(r#"{{"enabled":{}}}"#, !default));
        std::fs::write(RemoteSettings::path(&prefix), b"not json").unwrap();
        assert_eq!(RemoteSettings::load(&prefix).enabled, default);
        std::fs::write(RemoteSettings::path(&prefix), b"{}").unwrap();
        assert_eq!(RemoteSettings::load(&prefix).enabled, default);
        let _ = std::fs::remove_dir_all(&prefix);
    }

    #[test]
    fn the_service_runs_only_while_signed_in() {
        let prefix = temp("allowed");
        RemoteSettings { enabled: true, browsers: false }.save(&prefix).unwrap();
        assert!(!allowed(&prefix), "signed out");
        let dir = prefix.join("device/store");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("session"), "authorization: Bearer s\n").unwrap();
        std::fs::write(dir.join("account.json"), r#"{"origin":"https://gizlet.io","name":"Mae","email":"","user_id":"u1"}"#).unwrap();
        assert!(allowed(&prefix));
        RemoteSettings { enabled: false, browsers: false }.save(&prefix).unwrap();
        assert!(!allowed(&prefix), "switched off");
        let _ = std::fs::remove_dir_all(&prefix);
    }

    #[test]
    fn computers_find_the_handheld_by_its_key() {
        let key = "0123456789abcdef".repeat(4);
        assert_eq!(dnssd(443, &key), "[Service]\nName=%H\nType=_gizlet._tcp\nPort=443\nTxtText=v=1 k=0123456789abcdef\n");
        assert!(disconnect(&temp("disconnect"), "../x").is_err());
        let addresses = lan_addresses();
        assert!(addresses.len() <= 8);
        assert!(addresses.iter().all(|a| a.parse::<std::net::IpAddr>().is_ok_and(|ip| !ip.is_loopback())), "{addresses:?}");
    }

    #[test]
    fn the_unit_runs_the_cli_with_the_prefix() {
        let args = run_args("/usr/bin/gizlet", "/data");
        assert_eq!(args[args.len() - 3..], ["/usr/bin/gizlet", "remote", "serve"]);
        assert!(args.contains(&"--unit=gizlet-remote.service".to_string()));
        assert!(args.contains(&"--setenv=GIZLET_PREFIX=/data".to_string()));
        assert!(args.contains(&"--property=Restart=on-failure".to_string()));
    }

    #[test]
    #[cfg_attr(feature = "gizlet-os", ignore = "Gizlet OS keeps the status in the device's /run/gizlet")]
    fn a_status_counts_only_while_its_process_lives() {
        let prefix = temp("status");
        std::fs::create_dir_all(run_dir(&prefix)).unwrap();
        assert_eq!(Status::read(&prefix), None);
        let mine = Status { port: 8080, tls_port: Some(8443), pid: std::process::id() };
        std::fs::write(Status::path(&prefix), serde_json::to_vec(&mine).unwrap()).unwrap();
        assert_eq!(Status::read(&prefix), Some(mine));
        assert_eq!(mine.url("192.168.1.23"), "http://192.168.1.23:8080");
        assert_eq!(Status { port: 80, tls_port: None, pid: 1 }.url("gizlet-a1b2.local"), "http://gizlet-a1b2.local");
        assert_eq!(Status { port: 80, tls_port: None, pid: 1 }.url("2001:db8::23"), "http://[2001:db8::23]");
        assert_eq!(mine.url("2001:db8::23"), "http://[2001:db8::23]:8080");
        std::fs::write(Status::path(&prefix), br#"{"port":80,"pid":0}"#).unwrap();
        assert_eq!(Status::read(&prefix), None);
        std::fs::write(Status::path(&prefix), format!(r#"{{"port":80,"pid":{}}}"#, std::process::id())).unwrap();
        assert_eq!(Status::read(&prefix).map(|s| s.tls_port), Some(None), "a service from before HTTPS");
        let _ = std::fs::remove_dir_all(&prefix);
    }

    #[test]
    fn notices_read_as_written() {
        let notice: Notice = serde_json::from_str(r#"{"seq":3,"event":"updated","name":"Overeaten"}"#).unwrap();
        assert_eq!(notice, Notice { seq: 3, event: NoticeEvent::Updated, name: "Overeaten".into() });
    }

    #[test]
    fn the_tf2_card_is_where_the_disk_settings_mount_it() {
        let prefix = temp("tf2");
        let settings = prefix.join("device/settings");
        std::fs::create_dir_all(&settings).unwrap();
        assert_eq!(tf2_mount(&prefix), Some(PathBuf::from("/media/tf2")));
        std::fs::write(settings.join("r36s-disks.conf"), "tf2=/media/games\n").unwrap();
        assert_eq!(tf2_mount(&prefix), Some(PathBuf::from("/media/games")), "the older name");
        std::fs::write(settings.join("r36-disks.conf"), "# cards\nemmc=/media/inside\ntf2=/media/roms_2\n").unwrap();
        assert_eq!(tf2_mount(&prefix), Some(PathBuf::from("/media/roms_2")), "the newer name wins");
        std::fs::write(settings.join("r36-disks.conf"), "emmc=/media/tf2\n").unwrap();
        assert_eq!(tf2_mount(&prefix), None, "the internal card took its place");
        std::fs::write(settings.join("r36-disks.conf"), "tf2=/etc\n").unwrap();
        assert_eq!(tf2_mount(&prefix), None);
        let _ = std::fs::remove_dir_all(&prefix);
    }
}
