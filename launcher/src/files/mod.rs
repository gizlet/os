//! Wi-Fi Transfer: a web page on the local network for the files in the
//! current profile's home folder and on the TF2 card.
//!
//! The Launcher runs as root and can read the handheld's Gizlet session, so
//! the code that faces the network runs apart from it: `gizlet files serve`,
//! which the Launcher starts with `systemd-run --pipe` in a sandbox that sees
//! neither `/data` nor `/run/gizlet` ([`Link`]). The two talk in JSON lines
//! over the service's standard input and output ([`ToServer`],
//! [`FromServer`]); the service exits as soon as its input closes, so it
//! lives only while the Launcher's page is open.

// The service and the filesystem code use Unix's descriptors; elsewhere
// Wi-Fi Transfer reports that it cannot run.
#[cfg(unix)]
pub mod fs;
#[cfg(unix)]
mod http;
pub mod link;
#[cfg(unix)]
mod upload;
#[cfg(unix)]
mod zip;

pub use link::{Link, LinkEvent};

use serde::{Deserialize, Serialize};
use std::io::BufRead;
use std::path::PathBuf;

/// The places Wi-Fi Transfer reaches.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaceId {
    Home,
    Tf2,
}

impl PlaceId {
    pub fn parse(text: &str) -> Option<PlaceId> {
        match text {
            "home" => Some(PlaceId::Home),
            "tf2" => Some(PlaceId::Tf2),
            _ => None,
        }
    }

    pub fn word(self) -> &'static str {
        match self {
            PlaceId::Home => "home",
            PlaceId::Tf2 => "tf2",
        }
    }
}

/// The systemd unit the service runs as on Gizlet OS.
pub const UNIT: &str = "gizlet-files.service";

/// What the Launcher tells the service first: who and where.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Hello {
    /// The handheld's name, also its `.local` host name.
    pub device: String,
    /// The current profile's name.
    pub profile: String,
    /// The current profile's home folder: `/home` on Gizlet OS.
    pub home: PathBuf,
    /// Where the TF2 card is mounted when it is: `/media/tf2` on Gizlet OS.
    #[serde(default)]
    pub tf2: Option<PathBuf>,
}

/// How an install the web page asked for stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallPhase {
    /// Waiting for someone to press A or B on the handheld.
    Confirm,
    Installing,
    Done,
    /// B on the handheld.
    Declined,
    /// The installer refused it; `message` says why.
    Rejected,
}

impl InstallPhase {
    pub fn finished(self) -> bool {
        matches!(self, InstallPhase::Done | InstallPhase::Declined | InstallPhase::Rejected)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InstallState {
    pub id: String,
    pub state: InstallPhase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// A line from the Launcher to the service.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToServer {
    Hello(Hello),
    /// X on the handheld: every browser is signed out, uploads are cancelled,
    /// and the access code and key change.
    Reset(bool),
    Install(InstallState),
}

/// Where to reach the service, and how to pair with it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Ready {
    /// `http://ADDRESS[:PORT]` on each Wi-Fi and Ethernet connection; empty while offline.
    pub urls: Vec<String>,
    /// `http://NAME.local[:PORT]`.
    pub local: Option<String>,
    /// The six-digit access code.
    pub code: String,
    /// The one-time key a QR code carries after `#k=`.
    pub key: String,
}

impl Ready {
    /// What the QR code holds: the first address with the key.
    pub fn qr(&self) -> Option<String> {
        self.urls.first().map(|url| format!("{url}/#k={}", self.key))
    }
}

/// A browser that has paired and made a request within the last minute.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Client {
    pub id: u64,
    /// Such as `iPhone · Safari`.
    pub agent: String,
    /// The files its page still has waiting to upload, and their bytes.
    #[serde(default)]
    pub queued_files: u64,
    #[serde(default)]
    pub queued_bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Up,
    Down,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Transfer {
    pub id: String,
    pub dir: Direction,
    pub place: PlaceId,
    pub path: String,
    pub done: u64,
    pub total: u64,
    pub client: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Received {
    pub place: PlaceId,
    pub path: String,
    pub size: u64,
}

/// A `.gzl` the web page asks the handheld to install.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InstallRequest {
    pub id: String,
    pub place: PlaceId,
    pub path: String,
    pub client: u64,
}

/// A line from the service to the Launcher.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FromServer {
    /// At start, and again whenever an address, the code or the key changes.
    Ready(Ready),
    /// The browsers connected, whenever that changes.
    Clients(Vec<Client>),
    /// A transfer's progress, at most four times a second each.
    Transfer(Transfer),
    /// A transfer finished, failed or was cancelled.
    TransferEnd(String),
    /// An upload finished and has its name.
    Received(Received),
    Install(InstallRequest),
    /// A request that someone made, at most every 15 seconds: the page is in use.
    Activity,
}

/// `gizlet files serve`: reads [`Hello`] from standard input, serves until
/// the input closes, then deletes unfinished uploads and exits.
pub fn serve() -> Result<(), String> {
    let stdin = std::io::stdin();
    let mut first = String::new();
    stdin.lock().read_line(&mut first).map_err(|e| format!("cannot read the Launcher's hello: {e}"))?;
    let hello = match serde_json::from_str(first.trim()) {
        Ok(ToServer::Hello(hello)) => hello,
        Ok(_) => return Err("the Launcher's first line must be its hello".into()),
        Err(_) if first.is_empty() => return Err("standard input closed before the hello".into()),
        Err(e) => return Err(format!("cannot read the Launcher's hello: {e}")),
    };
    #[cfg(unix)]
    return http::serve(hello);
    #[cfg(not(unix))]
    {
        let _ = hello;
        Err("Wi-Fi Transfer runs on Gizlet OS, Linux and macOS".into())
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
/// URL-safe base64 without padding.
fn base64url(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, b)| n | (*b as u32) << (16 - 8 * i));
        for i in 0..=chunk.len() {
            out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    out
}

#[cfg_attr(not(unix), allow(dead_code))]
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg_attr(not(unix), allow(dead_code))]
/// Six random digits, evenly spread.
fn access_code() -> String {
    loop {
        let r = random(4);
        let n = u32::from_le_bytes([r[0], r[1], r[2], r[3]]);
        // Below the largest multiple of a million that fits, so each code is as likely.
        if n < 4_294_000_000 {
            return format!("{:06}", n % 1_000_000);
        }
    }
}

/// How a browser reads to people: its device and browser, from `User-Agent`.
pub fn agent_label(ua: &str) -> String {
    let device = if ua.contains("iPhone") {
        "iPhone"
    } else if ua.contains("iPad") {
        "iPad"
    } else if ua.contains("Android") {
        "Android"
    } else if ua.contains("CrOS") {
        "Chromebook"
    } else if ua.contains("Macintosh") || ua.contains("Mac OS X") {
        "Mac"
    } else if ua.contains("Windows") {
        "Windows"
    } else if ua.contains("Linux") {
        "Linux"
    } else {
        ""
    };
    let browser = if ua.contains("Edg/") || ua.contains("EdgA/") || ua.contains("EdgiOS/") {
        "Edge"
    } else if ua.contains("SamsungBrowser/") {
        "Samsung Internet"
    } else if ua.contains("MicroMessenger/") {
        "WeChat"
    } else if ua.contains("Firefox/") || ua.contains("FxiOS/") {
        "Firefox"
    } else if ua.contains("OPR/") {
        "Opera"
    } else if ua.contains("Chrome/") || ua.contains("CriOS/") {
        "Chrome"
    } else if ua.contains("Safari/") {
        "Safari"
    } else if ua.starts_with("curl/") {
        "curl"
    } else {
        ""
    };
    match (device, browser) {
        ("", "") => "Browser".into(),
        ("", b) => b.into(),
        (d, "") => d.into(),
        (d, b) => format!("{d} · {b}"),
    }
}

/// Reads JSON lines from `input` and sends each one, until it closes.
fn read_lines<T: for<'de> Deserialize<'de>>(input: impl BufRead, mut each: impl FnMut(T)) {
    for line in input.lines() {
        let Ok(line) = line else { break };
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        match serde_json::from_str(line) {
            Ok(message) => each(message),
            Err(error) => eprintln!("gizlet files: ignoring a line it cannot read: {error}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_read_as_the_issue_writes_them() {
        let hello: ToServer = serde_json::from_str(r#"{"hello":{"device":"gizlet-a1b2","profile":"小明","home":"/home","tf2":"/media/tf2"}}"#).unwrap();
        assert!(matches!(hello, ToServer::Hello(Hello { ref device, .. }) if device == "gizlet-a1b2"));
        assert_eq!(serde_json::from_str::<ToServer>(r#"{"reset":true}"#).unwrap(), ToServer::Reset(true));
        let install: ToServer = serde_json::from_str(r#"{"install":{"id":"i1","state":"rejected","message":"target"}}"#).unwrap();
        assert!(matches!(install, ToServer::Install(InstallState { state: InstallPhase::Rejected, .. })));
        assert_eq!(serde_json::to_string(&FromServer::Activity).unwrap(), r#""activity""#);
        assert_eq!(serde_json::to_string(&FromServer::TransferEnd("u1".into())).unwrap(), r#"{"transfer_end":"u1"}"#);
        let ready = Ready { urls: vec!["http://192.168.1.23".into()], local: None, code: "482913".into(), key: "Zq4".into() };
        assert_eq!(ready.qr().unwrap(), "http://192.168.1.23/#k=Zq4");
    }

    #[test]
    fn keys_and_codes_are_random_and_well_formed() {
        assert_eq!(base64url(b"\xff\xff\xff"), "____");
        assert_eq!(base64url(b"Ma"), "TWE");
        assert_eq!(base64url(&random(32)).len(), 43);
        let code = access_code();
        assert!(code.len() == 6 && code.bytes().all(|b| b.is_ascii_digit()));
        assert_ne!(random(16), random(16));
    }

    #[test]
    fn browsers_are_named_by_device_and_browser() {
        let iphone = "Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Mobile/15E148 Safari/604.1";
        assert_eq!(agent_label(iphone), "iPhone · Safari");
        let android = "Mozilla/5.0 (Linux; Android 15; Pixel 9) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36";
        assert_eq!(agent_label(android), "Android · Chrome");
        let edge = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0";
        assert_eq!(agent_label(edge), "Windows · Edge");
        assert_eq!(agent_label("curl/8.5.0"), "curl");
        assert_eq!(agent_label(""), "Browser");
    }
}
