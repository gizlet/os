//! The device's own id, and the gizlet.io account it signs in to.
//!
//! Package downloads from the official Gizlet site name the device in
//! `X-Gizlet-Device`: a random id made the first time it is needed and kept
//! in `<prefix>/device/store/device-id`. gizlet.io counts a download toward
//! the Fame of the account that made it, and the downloads a device made
//! before it signed in toward the account it signs in to.
//!
//! Signing in is OAuth's device flow, as the `gizlet-os` client: the device
//! shows a code, someone signed in to the site approves it at
//! `<site>/device`, and the device keeps the session it gets in
//! `<prefix>/device/store/session`, readable only by its owner. curl reads
//! the session from that file, so it never appears in a command line.
//!
//! The id and the session are device credentials: like every first-party
//! client's, they go only to the official site (`gizlet network site`), never
//! to a Store-only mirror or `GIZLET_STORE_API`, and a request that carries
//! them follows no redirect. A download the site sends elsewhere goes on
//! there without them.

use super::{curl, exchange, other, request, unexplained, Error, Store, JSON_LIMIT};
use crate::sites;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// The client gizlet.io knows Gizlet OS by.
pub const CLIENT_ID: &str = "gizlet-os";
const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";

/// The account the device is signed in to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    /// The official site it signed in on, such as `https://gizlet.io`.
    pub origin: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub email: String,
}

impl Account {
    /// Who it is, as the device shows it: the name, or else the email.
    pub fn label(&self) -> &str {
        if self.name.trim().is_empty() { &self.email } else { &self.name }
    }
}

/// A sign-in waiting for approval: the code to show, and where to enter it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceCode {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    #[serde(default)]
    pub verification_uri_complete: Option<String>,
    /// Seconds between asking whether it was approved.
    #[serde(default = "five")]
    pub interval: u64,
    /// Seconds until the code expires.
    pub expires_in: u64,
}

fn five() -> u64 {
    5
}

impl DeviceCode {
    /// Where to enter the code, as people type it: `gizlet.io/device`.
    pub fn address(&self) -> &str {
        let uri = &self.verification_uri;
        uri.strip_prefix("https://").or_else(|| uri.strip_prefix("http://")).unwrap_or(uri)
    }
}

/// A device id gizlet.io takes: 16 to 64 letters, digits, `-` and `_`.
pub fn is_device_id(id: &str) -> bool {
    (16..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// The scheme, host and port of a URL: `https://gizlet.io` of `https://gizlet.io/api`.
pub(super) fn origin_of(url: &str) -> &str {
    let start = url.find("://").map_or(0, |i| i + 3);
    let end = url[start..].find(['/', '?', '#']).map_or(url.len(), |i| start + i);
    &url[..end]
}

/// What the site said when asked whether the code was approved.
enum Answer {
    Pending,
    SlowDown,
    Session(String),
}

impl Store {
    fn device_id_path(&self) -> PathBuf {
        self.dir.join("device-id")
    }

    fn account_path(&self) -> PathBuf {
        self.dir.join("account.json")
    }

    fn session_path(&self) -> PathBuf {
        self.dir.join("session")
    }

    fn saved_device_id(&self) -> Option<String> {
        let id = fs::read_to_string(self.device_id_path()).ok()?;
        is_device_id(id.trim()).then(|| id.trim().into())
    }

    /// This device's id, made the first time it is asked for: under a lock, so
    /// a download and a sign-in asking at once get the same one.
    pub fn device_id(&self) -> Result<String, Error> {
        if let Some(id) = self.saved_device_id() {
            return Ok(id);
        }
        fs::create_dir_all(&self.dir).map_err(other)?;
        let lock = fs::File::options().create(true).truncate(false).write(true).open(self.dir.join(".device-id.lock")).map_err(other)?;
        lock.lock().map_err(other)?;
        if let Some(id) = self.saved_device_id() {
            return Ok(id);
        }
        let mut bytes = [0u8; 16];
        fs::File::open("/dev/urandom").and_then(|mut random| random.read_exact(&mut bytes)).map_err(other)?;
        let id: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        crate::write_atomic(&self.device_id_path(), id.as_bytes()).map_err(other)?;
        Ok(id)
    }

    /// The account the device is signed in to, if it is.
    pub fn account(&self) -> Option<Account> {
        if !self.session_path().is_file() {
            return None;
        }
        serde_json::from_slice(&fs::read(self.account_path()).ok()?).ok()
    }

    /// curl's argument that sends the session: the file it reads the header from.
    fn session_header(&self) -> String {
        format!("@{}", self.session_path().display())
    }

    /// The official site's origin, which alone gets the device's credentials.
    pub(super) fn official(&self) -> String {
        sites::current(&self.prefix).origin()
    }

    /// Names the device on a download from `url`, and its account when it is
    /// signed in, if `url` is on the `official` site; such a request follows
    /// no redirect. Whether it carries them.
    pub(super) fn identify(&self, curl: &mut Command, url: &str, official: &str) -> bool {
        if origin_of(url) != official {
            return false;
        }
        curl.args(["--max-redirs", "0"]);
        if let Ok(id) = self.device_id() {
            curl.args(["-H", &format!("x-gizlet-device: {id}")]);
        }
        if self.account().is_some() {
            curl.arg("-H").arg(self.session_header());
        }
        true
    }

    /// A request to the official site's API that may carry credentials: it follows no redirect.
    fn official_curl(url: &str) -> Command {
        let mut c = curl(url);
        c.args(["--max-redirs", "0"]);
        c
    }

    /// Asks the official site for a code to sign this device in with.
    pub fn sign_in_code(&self) -> Result<DeviceCode, Error> {
        let url = format!("{}/api/v1/auth/device/code", self.official());
        let mut c = Self::official_curl(&url);
        c.args(["-H", "content-type: application/json", "--data-binary", "@-"]);
        let body = serde_json::json!({ "client_id": CLIENT_ID }).to_string();
        let code: DeviceCode = serde_json::from_slice(&request(&url, c, Some(&body), JSON_LIMIT)?).map_err(other)?;
        if code.device_code.is_empty() || code.user_code.is_empty() || code.verification_uri.is_empty() {
            return Err(Error::Other("gizlet.io sent an invalid sign-in code".into()));
        }
        Ok(code)
    }

    /// Waits until someone approves `code` at its address, then keeps the
    /// session and returns the account. Ends early once `cancelled` says so.
    pub fn sign_in(&self, code: &DeviceCode, cancelled: &dyn Fn() -> bool) -> Result<Account, Error> {
        let origin = self.official();
        let deadline = Instant::now() + Duration::from_secs(code.expires_in.max(1));
        let mut interval = code.interval.clamp(1, 60);
        let session = loop {
            let next = Instant::now() + Duration::from_secs(interval);
            while Instant::now() < next {
                if cancelled() {
                    return Err(Error::Cancelled);
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            if Instant::now() >= deadline {
                return Err(Error::Api { status: 400, code: "expired_token".into(), message: "the code expired".into() });
            }
            match self.poll(&origin, code) {
                // A dropped connection is asked again until the code expires.
                Ok(Answer::Pending) | Err(Error::Offline) => {}
                Ok(Answer::SlowDown) => interval += 5,
                Ok(Answer::Session(session)) => break session,
                Err(error) => return Err(error),
            }
        };
        self.keep_session(&session)?;
        match self.whoami(&origin) {
            Ok(account) => {
                crate::write_atomic(&self.account_path(), &serde_json::to_vec_pretty(&account).unwrap_or_default()).map_err(other)?;
                Ok(account)
            }
            Err(error) => {
                self.forget();
                Err(error)
            }
        }
    }

    /// Asks once whether `code` was approved, naming the device, whose
    /// earlier downloads then count for the account.
    fn poll(&self, origin: &str, code: &DeviceCode) -> Result<Answer, Error> {
        #[derive(Deserialize)]
        struct Granted {
            access_token: String,
        }
        #[derive(Deserialize)]
        struct Refused {
            error: String,
            #[serde(default)]
            error_description: Option<String>,
        }
        let url = format!("{origin}/api/v1/auth/device/token");
        let body = serde_json::json!({ "grant_type": DEVICE_GRANT, "device_code": code.device_code, "client_id": CLIENT_ID }).to_string();
        let mut c = Self::official_curl(&url);
        c.args(["-H", "content-type: application/json", "--data-binary", "@-"]);
        if let Ok(id) = self.device_id() {
            c.args(["-H", &format!("x-gizlet-device: {id}")]);
        }
        let (status, body) = exchange(&url, c, Some(&body), JSON_LIMIT)?;
        if (200..300).contains(&status) {
            let granted: Granted = serde_json::from_slice(&body).map_err(other)?;
            return Ok(Answer::Session(granted.access_token));
        }
        match serde_json::from_slice::<Refused>(&body) {
            Ok(refused) if refused.error == "authorization_pending" => Ok(Answer::Pending),
            Ok(refused) if refused.error == "slow_down" => Ok(Answer::SlowDown),
            Ok(refused) => Err(Error::Api { status, message: refused.error_description.unwrap_or_else(|| refused.error.clone()), code: refused.error }),
            Err(_) => Err(unexplained(status)),
        }
    }

    /// Keeps the session where curl reads it: a header, readable only by its owner.
    fn keep_session(&self, session: &str) -> Result<(), Error> {
        if session.is_empty() || !session.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(Error::Other("gizlet.io sent an invalid session".into()));
        }
        write_private(&self.session_path(), format!("authorization: Bearer {session}\n").as_bytes()).map_err(other)
    }

    /// The account the kept session belongs to.
    fn whoami(&self, origin: &str) -> Result<Account, Error> {
        #[derive(Deserialize)]
        struct Me {
            user: User,
        }
        #[derive(Deserialize)]
        struct User {
            #[serde(default)]
            name: String,
            #[serde(default)]
            email: String,
        }
        let url = format!("{origin}/api/v1/me");
        let mut c = Self::official_curl(&url);
        c.arg("-H").arg(self.session_header());
        let me: Me = serde_json::from_slice(&request(&url, c, None, JSON_LIMIT)?).map_err(other)?;
        Ok(Account { origin: origin.into(), name: me.user.name, email: me.user.email })
    }

    /// Signs the device out: it forgets the session at once, and the official
    /// site ends it when it can be reached.
    pub fn sign_out(&self) {
        self.detach_session();
        self.end_detached_sessions();
    }

    /// Forgets the session now, keeping it aside (`session.*.ending`) only to
    /// end it on the site: downloads and the account no longer use it, and a
    /// new sign-in meanwhile keeps its own.
    pub fn detach_session(&self) {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
        let _ = fs::rename(self.session_path(), self.dir.join(format!("session.{}-{nanos}.ending", std::process::id())));
        let _ = fs::remove_file(self.account_path());
    }

    /// Asks the official site to end every session set aside, including ones
    /// a launcher that quit meanwhile left; each is deleted once the site
    /// answered, or after a day, when it has expired anyway.
    pub fn end_detached_sessions(&self) {
        let origin = self.official();
        for entry in fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !(name.starts_with("session.") && name.ends_with(".ending")) {
                continue;
            }
            let path = entry.path();
            let url = format!("{origin}/api/v1/auth/sign-out");
            let mut c = Self::official_curl(&url);
            c.args(["-H", "content-type: application/json", "-H", &format!("origin: {origin}"), "--data-binary", "@-"]);
            c.arg("-H").arg(format!("@{}", path.display()));
            let ended = match request(&url, c, Some("{}"), JSON_LIMIT) {
                Ok(_) | Err(Error::Api { status: 401, .. }) => true,
                Err(error) => {
                    eprintln!("gizlet store: signing out of {origin}: {error}");
                    false
                }
            };
            let old = entry.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age > Duration::from_secs(86_400));
            if ended || old {
                let _ = fs::remove_file(&path);
            }
        }
    }

    fn forget(&self) {
        let _ = fs::remove_file(self.session_path());
        let _ = fs::remove_file(self.account_path());
    }
}

/// Writes a file only its owner can read, replacing it whole.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(dir)?;
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apps::Library;

    #[test]
    fn the_device_id_is_made_once_and_kept() {
        let dir = crate::apps::tests::temp("store-device-id");
        let store = Store::with_api(&Library::new(dir.clone()), "https://gizlet.io/api");
        let id = store.device_id().unwrap();
        assert!(is_device_id(&id), "{id}");
        assert_eq!(store.device_id().unwrap(), id);
        assert_eq!(Store::new(&Library::new(dir.clone())).device_id().unwrap(), id);
        fs::write(store.device_id_path(), "short").unwrap();
        let made = store.device_id().unwrap();
        assert!(is_device_id(&made) && made != id);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_device_id_asked_for_at_once_is_one_id() {
        let dir = crate::apps::tests::temp("store-device-id-race");
        let store = Store::with_api(&Library::new(dir.clone()), "https://gizlet.io/api");
        let ids: Vec<String> = (0..8)
            .map(|_| {
                let store = store.clone();
                std::thread::spawn(move || store.device_id().unwrap())
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|t| t.join().unwrap())
            .collect();
        assert!(ids.iter().all(|id| *id == ids[0]), "{ids:?}");
        assert_eq!(store.device_id().unwrap(), ids[0]);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn signing_out_forgets_the_session_at_once_and_spares_a_newer_one() {
        let dir = crate::apps::tests::temp("store-detach");
        let store = Store::with_api(&Library::new(dir.clone()), "https://gizlet.io/api");
        let account = Account { origin: "https://gizlet.io".into(), name: "Mae".into(), email: "mae@example.com".into() };
        store.keep_session("old.session").unwrap();
        crate::write_atomic(&store.account_path(), &serde_json::to_vec(&account).unwrap()).unwrap();
        store.detach_session();
        assert_eq!(store.account(), None);
        assert!(!store.session_path().exists());
        let ending: Vec<_> = fs::read_dir(&store.dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.ends_with(".ending")).collect();
        assert_eq!(ending.len(), 1, "{ending:?}");
        assert_eq!(fs::read_to_string(store.dir.join(&ending[0])).unwrap(), "authorization: Bearer old.session\n");
        // A sign-in while the old session ends keeps its own.
        store.keep_session("new.session").unwrap();
        assert_eq!(fs::read_to_string(store.session_path()).unwrap(), "authorization: Bearer new.session\n");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn device_ids_are_what_gizlet_io_takes() {
        assert!(is_device_id("0123456789abcdef"));
        assert!(is_device_id(&"A-z_".repeat(16)));
        assert!(!is_device_id("0123456789abcde"));
        assert!(!is_device_id(&"a".repeat(65)));
        assert!(!is_device_id("0123456789abcdef "));
    }

    #[test]
    fn origins() {
        assert_eq!(origin_of("https://gizlet.io/api"), "https://gizlet.io");
        assert_eq!(origin_of("https://gizlet.io/assets/github.com/a/b/v1/x.gzl"), "https://gizlet.io");
        assert_eq!(origin_of("http://127.0.0.1:8787?x=1"), "http://127.0.0.1:8787");
        assert_ne!(origin_of("https://gizlet.io.example/api"), origin_of("https://gizlet.io/api"));
    }

    #[test]
    fn credentials_go_only_to_the_official_site_and_follow_no_redirect() {
        let dir = crate::apps::tests::temp("store-identify");
        let store = Store::with_api(&Library::new(dir.clone()), "https://mirror.example/api");
        let args = |url: &str| {
            let mut c = Command::new("curl");
            let carried = store.identify(&mut c, url, "https://gizlet.io");
            assert_eq!(carried, c.get_args().len() > 0);
            c.get_args().map(|a| a.to_string_lossy().into_owned()).collect::<Vec<_>>()
        };
        let id = store.device_id().unwrap();
        let named = vec!["--max-redirs".to_string(), "0".into(), "-H".into(), format!("x-gizlet-device: {id}")];
        assert_eq!(args("https://gizlet.io/assets/a.gzl"), named);
        assert!(args("https://mirror.example/assets/a.gzl").is_empty());

        store.keep_session("abc.def").unwrap();
        let account = Account { origin: "https://gizlet.io".into(), name: "Mae".into(), email: "mae@example.com".into() };
        crate::write_atomic(&store.account_path(), &serde_json::to_vec(&account).unwrap()).unwrap();
        assert_eq!(store.account(), Some(account));
        let session = format!("@{}", store.session_path().display());
        assert_eq!(args("https://gizlet.io/assets/a.gzl"), [named.clone(), vec!["-H".into(), session]].concat());
        assert!(args("https://github.com/a/b/releases/download/v1/a.gzl").is_empty());
        assert!(args("https://gizlet.io.example/assets/a.gzl").is_empty());
        assert!(args("http://gizlet.io/assets/a.gzl").is_empty());
        assert_eq!(fs::read_to_string(store.session_path()).unwrap(), "authorization: Bearer abc.def\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(store.session_path()).unwrap().permissions().mode() & 0o777, 0o600);
        }
        assert!(store.keep_session("a b").is_err());
        assert!(store.keep_session("a\nx-other: 1").is_err());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn reads_device_codes() {
        let code: DeviceCode = serde_json::from_str(r#"{"device_code":"d","user_code":"GHVKF9WT","verification_uri":"https://gizlet.io/device","verification_uri_complete":"https://gizlet.io/device?user_code=GHVKF9WT","expires_in":900}"#).unwrap();
        assert_eq!(code.interval, 5);
        assert_eq!(code.address(), "gizlet.io/device");
    }
}
