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
//! client's, they go only to the current Gizlet site (`gizlet network site`),
//! and a request that carries them follows no redirect. A download the site
//! sends elsewhere goes on there without them.

gizlet_base::same_target!();

pub mod gizlet_io;
pub mod wifi_access;

use crate::gizlet_io::{http_exchange_with, json_status, other, unexplained, Error, JSON_LIMIT};
use crate::wifi_access::{Identity, LanReport};
use gizlet_base::sites::{self, origin_of};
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
    /// The account's id on the site: whom tickets for Wi-Fi Access must name
    /// (`gizlet remote serve`). Empty until the site was asked since a
    /// Launcher that knows it.
    #[serde(default)]
    pub user_id: String,
    /// When the session ends unless the site extends it (Unix seconds), as
    /// the site last said; the site extends a session that is used.
    #[serde(default)]
    pub expires_at: Option<u64>,
}

impl Account {
    /// Who it is, as the device shows it: the name, or else the email.
    pub fn label(&self) -> &str {
        if self.name.trim().is_empty() { &self.email } else { &self.name }
    }
}

/// What the device tells its account it is (`PUT /api/v1/me/device`), which
/// the account page on gizlet.io lists it by: its hostname, its model and
/// the Gizlet OS release it runs, as Settings → System shows them, and how
/// computers of the account reach it over Wi-Fi (`lan`, null when it cannot
/// say).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DeviceInfo {
    pub name: Option<String>,
    pub model: Option<String>,
    pub os_version: Option<String>,
    pub lan: Option<LanReport>,
}

impl DeviceInfo {
    /// This device, now. A development build has no release to name.
    pub fn detect() -> DeviceInfo {
        let name = gizlet_base::machine::hostname();
        let name = name.trim();
        DeviceInfo {
            name: (!name.is_empty()).then(|| name.to_string()),
            model: gizlet_base::machine::model(),
            os_version: gizlet_base::version::launcher_release_tag().map(|tag| tag.trim_start_matches('v').to_string()),
            lan: None,
        }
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

    /// The URL a phone's camera opens to approve this code:
    /// `verification_uri_complete` when the site provides it, otherwise
    /// `verification_uri` with `?user_code=...`.
    pub fn qr_url(&self) -> String {
        if let Some(complete) = self.verification_uri_complete.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            return complete.to_string();
        }
        let sep = if self.verification_uri.contains('?') { '&' } else { '?' };
        format!("{}{sep}user_code={}", self.verification_uri, self.user_code)
    }
}

/// A device id gizlet.io takes: 16 to 64 letters, digits, `-` and `_`.
pub fn is_device_id(id: &str) -> bool {
    (16..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// What the site said when asked whether the code was approved.
enum Answer {
    Pending,
    SlowDown,
    /// The session, and how many seconds it lasts.
    Session(String, Option<u64>),
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

/// Unix seconds of an ISO 8601 time in UTC, as the site writes them: `2026-12-10T08:00:00.000Z`.
pub fn unix_time(iso: &str) -> Option<u64> {
    let b = iso.as_bytes();
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' || !iso.ends_with('Z') {
        return None;
    }
    let num = |range: std::ops::Range<usize>| iso.get(range)?.parse::<i64>().ok();
    let (y, m, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (hh, mm, ss) = (num(11..13)?, num(14..16)?, num(17..19)?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || hh > 23 || mm > 59 || ss > 60 {
        return None;
    }
    // Days from the civil date (Howard Hinnant's algorithm).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    u64::try_from(days * 86_400 + hh * 3600 + mm * 60 + ss).ok()
}

/// A file only for this process and moment, beside the session: `session.<pid>-<nanos>.<what>`.
fn session_aside(dir: &Path, what: &str) -> PathBuf {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    dir.join(format!("session.{}-{nanos}.{what}", std::process::id()))
}

/// Whether the handheld whose data root is `prefix` is signed in to a Gizlet account.
pub fn signed_in(prefix: &Path) -> bool {
    Device::new(prefix).account().is_some()
}

/// The device as gizlet.io knows it: its id, and the account it is signed in to. Both are kept
/// in the Store's folder, `<prefix>/device/store`.
#[derive(Clone)]
pub struct Device {
    prefix: PathBuf,
    dir: PathBuf,
}

impl Device {
    /// The device whose data root is `prefix`.
    pub fn new(prefix: &Path) -> Device {
        let prefix = std::path::absolute(prefix).unwrap_or_else(|_| prefix.to_path_buf());
        Device { dir: prefix.join("device/store"), prefix }
    }

    fn id_path(&self) -> PathBuf {
        self.dir.join("device-id")
    }

    fn account_path(&self) -> PathBuf {
        self.dir.join("account.json")
    }

    fn session_path(&self) -> PathBuf {
        self.dir.join("session")
    }

    fn saved_id(&self) -> Option<String> {
        let id = fs::read_to_string(self.id_path()).ok()?;
        is_device_id(id.trim()).then(|| id.trim().into())
    }

    /// This device's id, made the first time it is asked for: under a lock, so
    /// a download and a sign-in asking at once get the same one.
    pub fn id(&self) -> Result<String, Error> {
        if let Some(id) = self.saved_id() {
            return Ok(id);
        }
        fs::create_dir_all(&self.dir).map_err(other)?;
        let lock = fs::File::options().create(true).truncate(false).write(true).open(self.dir.join(".device-id.lock")).map_err(other)?;
        lock.lock().map_err(other)?;
        if let Some(id) = self.saved_id() {
            return Ok(id);
        }
        let mut bytes = [0u8; 16];
        fs::File::open("/dev/urandom").and_then(|mut random| random.read_exact(&mut bytes)).map_err(other)?;
        let id: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        gizlet_base::write_atomic(&self.id_path(), id.as_bytes()).map_err(other)?;
        Ok(id)
    }

    /// Held while the session and the account change, so a sign-in, a
    /// sign-out and a check of the session never mix theirs.
    fn account_lock(&self) -> Result<fs::File, Error> {
        fs::create_dir_all(&self.dir).map_err(other)?;
        let lock = fs::File::options().create(true).truncate(false).write(true).open(self.dir.join(".account.lock")).map_err(other)?;
        lock.lock().map_err(other)?;
        Ok(lock)
    }

    /// The account the device is signed in to, if it is and its session has
    /// not run out.
    pub fn account(&self) -> Option<Account> {
        if !self.session_path().is_file() {
            return None;
        }
        let account: Account = serde_json::from_slice(&fs::read(self.account_path()).ok()?).ok()?;
        account.expires_at.is_none_or(|t| t > unix_now()).then_some(account)
    }

    /// The session's token while the device is signed in: what the AI
    /// gateway (`gizlet_ai`) sends the official site as its bearer token.
    pub fn session_token(&self) -> Option<String> {
        self.account()?;
        let text = fs::read_to_string(self.session_path()).ok()?;
        let (name, value) = text.trim().split_once(':')?;
        let token = value.trim().strip_prefix("Bearer ")?.trim();
        (name.trim().eq_ignore_ascii_case("authorization") && !token.is_empty() && token.bytes().all(|b| b.is_ascii_graphic()))
            .then(|| token.to_string())
    }

    /// curl's argument that sends the session: the file it reads the header from.
    fn session_header(&self) -> String {
        format!("@{}", self.session_path().display())
    }

    /// The official site's origin, which alone gets the device's credentials.
    pub fn official(&self) -> String {
        sites::current(&self.prefix).origin()
    }

    /// Names the device on a download from `url`, and its account when it is
    /// signed in, if `url` is on the `official` site; such a request follows
    /// no redirect. Whether it carries them.
    pub fn identify(&self, curl: &mut Command, url: &str, official: &str) -> bool {
        if origin_of(url) != official {
            return false;
        }
        curl.args(["--max-redirs", "0"]);
        if let Ok(id) = self.id() {
            curl.args(["-H", &format!("x-gizlet-device: {id}")]);
        }
        if self.account().is_some() {
            curl.arg("-H").arg(self.session_header());
        }
        true
    }

    /// Sends a JSON request to the official site via the shared `reqwest` pool without following redirects.
    pub fn official_request(
        method: reqwest::Method,
        url: &str,
        headers: Vec<(String, String)>,
        body: Option<String>,
    ) -> Result<Vec<u8>, Error> {
        let (status, out) = http_exchange_with(
            method,
            url,
            Some("application/json"),
            headers,
            body,
            JSON_LIMIT,
            Duration::from_secs(30),
            false,
        )?;
        json_status(status, out)
    }

    /// Reads the `authorization: Bearer ...` header stored privately in `header_file`.
    fn read_header_file(header_file: &Path) -> Result<(String, String), Error> {
        let bytes = fs::read(header_file).map_err(other)?;
        Self::parse_header_bytes(&bytes)
    }

    fn parse_header_bytes(bytes: &[u8]) -> Result<(String, String), Error> {
        let text = std::str::from_utf8(bytes).map_err(|_| Error::Other("invalid session header file".into()))?;
        let line = text.lines().next().unwrap_or("").trim();
        let (name, value) = line
            .split_once(':')
            .ok_or_else(|| Error::Other("invalid session header file".into()))?;
        let (name, value) = (name.trim(), value.trim());
        if name.is_empty() || value.is_empty() {
            return Err(Error::Other("empty session header".into()));
        }
        Ok((name.to_string(), value.to_string()))
    }

    /// Sends an authenticated JSON request to `path` on the official site without following
    /// redirects. If the site answers 401 for the session that was sent, removes the expired
    /// session and account files under `account_lock` so a concurrent re-sign-in is preserved.
    pub fn authorized(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<String>,
    ) -> Result<Vec<u8>, Error> {
        if !path.starts_with('/') {
            return Err(Error::Other("authorized request path must start with '/'".into()));
        }
        if self.account().is_none() {
            return Err(Error::Api {
                status: 401,
                code: "unauthorized".into(),
                message: "sign in first".into(),
            });
        }
        let session = self.session_path();
        let used = fs::read(&session).map_err(|_| Error::Api {
            status: 401,
            code: "unauthorized".into(),
            message: "sign in first".into(),
        })?;
        let auth = Self::parse_header_bytes(&used)?;
        let url = format!("{}{path}", self.official());
        let result = Self::official_request(method, &url, vec![auth], body);
        if matches!(&result, Err(Error::Api { status: 401, .. })) {
            if let Ok(_lock) = self.account_lock() {
                if fs::read(&session).is_ok_and(|now| now == used) {
                    self.forget();
                }
            }
        }
        result
    }

    /// Asks the official site for a code to sign this device in with.
    pub fn sign_in_code(&self) -> Result<DeviceCode, Error> {
        let url = format!("{}/api/v1/auth/device/code", self.official());
        let body = serde_json::json!({ "client_id": CLIENT_ID }).to_string();
        let bytes = Self::official_request(reqwest::Method::POST, &url, Vec::new(), Some(body))?;
        let code: DeviceCode = serde_json::from_slice(&bytes).map_err(other)?;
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
                Ok(Answer::Session(session, lasts)) => break (session, lasts),
                Err(error) => return Err(error),
            }
        };
        // This sign-in's own session until it is the device's: another sign-in meanwhile keeps its own.
        let pending = session_aside(&self.dir, "pending");
        write_private(&pending, header(&session.0)?.as_bytes()).map_err(other)?;
        let account = match self.whoami(&origin, &pending) {
            Ok(Some(account)) => account,
            Ok(None) => {
                let _ = fs::remove_file(&pending);
                return Err(Error::Other("gizlet.io did not accept the new session".into()));
            }
            Err(error) => {
                self.set_aside(&pending);
                return Err(error);
            }
        };
        // A new LAN key for the new account: tickets for the one before name another.
        gizlet_device::lan::reset_account(&self.prefix);
        if let Err(error) = Identity::renew(&self.prefix, gizlet_base::machine::hostname().trim()) {
            eprintln!("gizlet store: {error}");
        }
        // The account lists the device by what it says it is; saying it is not part of signing in.
        self.report_with(&origin, &pending);
        let account = Account { expires_at: account.expires_at.or(session.1.map(|s| unix_now() + s)), ..account };
        let _lock = self.account_lock()?;
        if cancelled() {
            self.set_aside(&pending);
            return Err(Error::Cancelled);
        }
        fs::rename(&pending, self.session_path()).map_err(other)?;
        gizlet_base::write_atomic(&self.account_path(), &serde_json::to_vec_pretty(&account).unwrap_or_default()).map_err(other)?;
        Ok(account)
    }

    /// Asks the site whether the session is still good: one it no longer
    /// knows is forgotten, and a good one brings the account's name and when
    /// it ends up to date, and hears what the device is now. Then ends the
    /// sessions set aside to end. Offline, nothing changes. Whether the device
    /// is signed in after.
    pub fn check_account(&self) -> bool {
        let session = self.session_path();
        if let Ok(used) = fs::read(&session) {
            let origin = self.official();
            let answer = self.whoami(&origin, &session);
            let mut good = false;
            if let Ok(_lock) = self.account_lock() {
                // Only for the session asked about: a sign-in or sign-out meanwhile stands.
                if fs::read(&session).is_ok_and(|now| now == used) {
                    match answer {
                        Ok(Some(account)) => {
                            let _ = gizlet_base::write_atomic(&self.account_path(), &serde_json::to_vec_pretty(&account).unwrap_or_default());
                            good = true;
                        }
                        Ok(None) | Err(Error::Api { status: 401, .. }) => self.forget(),
                        Err(_) => {}
                    }
                }
            }
            if good {
                self.report_with(&origin, &session);
            }
        }
        self.end_detached_sessions();
        self.account().is_some()
    }

    /// Tells the account what the device is now, as after its hostname
    /// changed: only while it is signed in, and only the official site.
    /// Returns the LAN hostname and addresses reported when the request succeeded.
    pub fn report(&self) -> Option<wifi_access::LanSnapshot> {
        self.account()?;
        self.report_with(&self.official(), &self.session_path())
    }

    /// Tells `origin` what this device is, with the session in `header_file`.
    /// The site lists the device by it; a failure only waits for the next
    /// time, so it is noted on stderr and nothing more.
    fn report_with(&self, origin: &str, header_file: &Path) -> Option<wifi_access::LanSnapshot> {
        let lan = wifi_access::lan_report(&self.prefix);
        let reported = lan.as_ref().map(|r| wifi_access::LanSnapshot {
            host: r.host.clone(),
            addresses: r.addresses.clone(),
        });
        let info = DeviceInfo { lan, ..DeviceInfo::detect() };
        match self.put_device(origin, header_file, &info) {
            Ok(()) => Some(reported.unwrap_or_else(wifi_access::LanSnapshot::current)),
            Err(error) => {
                if !matches!(error, Error::Offline) {
                    eprintln!("gizlet store: telling {origin} what this device is: {error}");
                }
                None
            }
        }
    }

    fn put_device(&self, origin: &str, header_file: &Path, info: &DeviceInfo) -> Result<(), Error> {
        let url = format!("{origin}/api/v1/me/device");
        let auth = Self::read_header_file(header_file)?;
        let body = serde_json::to_string(info).map_err(other)?;
        Self::official_request(reqwest::Method::PUT, &url, vec![auth], Some(body)).map(|_| ())
    }

    /// Asks once whether `code` was approved, naming the device, whose
    /// earlier downloads then count for the account.
    fn poll(&self, origin: &str, code: &DeviceCode) -> Result<Answer, Error> {
        #[derive(Deserialize)]
        struct Granted {
            access_token: String,
            #[serde(default)]
            expires_in: Option<u64>,
        }
        #[derive(Deserialize)]
        struct Refused {
            error: String,
            #[serde(default)]
            error_description: Option<String>,
        }
        let url = format!("{origin}/api/v1/auth/device/token");
        let body = serde_json::json!({ "grant_type": DEVICE_GRANT, "device_code": code.device_code, "client_id": CLIENT_ID }).to_string();
        let mut headers = Vec::new();
        if let Ok(id) = self.id() {
            headers.push(("x-gizlet-device".into(), id));
        }
        let (status, body) = http_exchange_with(
            reqwest::Method::POST,
            &url,
            Some("application/json"),
            headers,
            Some(body),
            JSON_LIMIT,
            Duration::from_secs(30),
            false,
        )?;
        if (200..300).contains(&status) {
            let granted: Granted = serde_json::from_slice(&body).map_err(other)?;
            return Ok(Answer::Session(granted.access_token, granted.expires_in));
        }
        match serde_json::from_slice::<Refused>(&body) {
            Ok(refused) if refused.error == "authorization_pending" => Ok(Answer::Pending),
            Ok(refused) if refused.error == "slow_down" => Ok(Answer::SlowDown),
            Ok(refused) => Err(Error::Api { status, message: refused.error_description.unwrap_or_else(|| refused.error.clone()), code: refused.error }),
            Err(_) => Err(unexplained(status)),
        }
    }

    /// Keeps the session where curl reads it: a header, readable only by its owner.
    #[cfg(test)]
    fn keep_session(&self, session: &str) -> Result<(), Error> {
        write_private(&self.session_path(), header(session)?.as_bytes()).map_err(other)
    }

    /// The account the session in `header_file` belongs to, and when it
    /// ends; None when the site does not know the session.
    fn whoami(&self, origin: &str, header_file: &Path) -> Result<Option<Account>, Error> {
        #[derive(Deserialize)]
        struct Found {
            session: Session,
            user: User,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Session {
            #[serde(default)]
            expires_at: Option<String>,
        }
        #[derive(Deserialize)]
        struct User {
            #[serde(default)]
            id: String,
            #[serde(default)]
            name: String,
            #[serde(default)]
            email: String,
        }
        let url = format!("{origin}/api/v1/auth/get-session");
        let auth = Self::read_header_file(header_file)?;
        let bytes = Self::official_request(reqwest::Method::GET, &url, vec![auth], None)?;
        let found: Option<Found> = serde_json::from_slice(&bytes).map_err(other)?;
        Ok(found.map(|f| Account {
            origin: origin.into(),
            name: f.user.name,
            email: f.user.email,
            user_id: f.user.id,
            expires_at: f.session.expires_at.as_deref().and_then(unix_time),
        }))
    }

    /// Whether the signed-in account has connected an AI provider (OpenRouter)
    /// on the site, which the AI gateway's requests are billed to. A session
    /// the site no longer knows is an `Api` error with status 401.
    pub fn ai_provider_connected(&self) -> Result<bool, Error> {
        #[derive(Deserialize)]
        struct Connection {
            #[serde(default)]
            connected_at: Option<String>,
        }
        if self.account().is_none() {
            return Err(Error::Api { status: 401, code: "unauthorized".into(), message: "not signed in".into() });
        }
        let url = format!("{}/api/v1/me/openrouter", self.official());
        let auth = Self::read_header_file(&self.session_path())?;
        let bytes = Self::official_request(reqwest::Method::GET, &url, vec![auth], None)?;
        let connection: Connection = serde_json::from_slice(&bytes).map_err(other)?;
        Ok(connection.connected_at.is_some())
    }

    /// Keeps a session aside to end it on the site (`session.*.ending`).
    fn set_aside(&self, session: &Path) {
        let _ = fs::rename(session, session_aside(&self.dir, "ending"));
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
        let _lock = self.account_lock();
        self.set_aside(&self.session_path());
        let _ = fs::remove_file(self.account_path());
        Identity::remove(&self.prefix);
        gizlet_device::lan::reset_account(&self.prefix);
    }

    /// Asks the official site to end every session set aside, including ones
    /// a launcher that quit meanwhile left; each is deleted once the site
    /// answered, or after a week, when it has expired anyway. A sign-in that
    /// stopped before it finished leaves a `.pending` one: after an hour it
    /// is ended too.
    pub fn end_detached_sessions(&self) {
        let mut origin = None;
        for entry in fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let age = entry.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).unwrap_or_default();
            let stale_pending = name.ends_with(".pending") && age > Duration::from_secs(3600);
            if !(name.starts_with("session.") && (name.ends_with(".ending") || stale_pending)) {
                continue;
            }
            let path = entry.path();
            let Ok(auth) = Self::read_header_file(&path) else {
                let _ = fs::remove_file(&path);
                continue;
            };
            let origin = origin.get_or_insert_with(|| self.official());
            let url = format!("{origin}/api/v1/auth/sign-out");
            let headers = vec![("origin".into(), origin.clone()), auth];
            let ended = match Self::official_request(reqwest::Method::POST, &url, headers, Some("{}".into())) {
                Ok(_) | Err(Error::Api { status: 401, .. }) => true,
                Err(error) => {
                    eprintln!("gizlet store: signing out of {origin}: {error}");
                    false
                }
            };
            if ended || age > Duration::from_secs(8 * 86_400) {
                let _ = fs::remove_file(&path);
            }
        }
    }

    fn forget(&self) {
        let _ = fs::remove_file(self.session_path());
        let _ = fs::remove_file(self.account_path());
        Identity::remove(&self.prefix);
        gizlet_device::lan::reset_account(&self.prefix);
    }
}

/// The header curl sends a session in, from a file.
fn header(session: &str) -> Result<String, Error> {
    if session.is_empty() || !session.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(Error::Other("gizlet.io sent an invalid session".into()));
    }
    Ok(format!("authorization: Bearer {session}\n"))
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

/// One Virtual LAN Gateway returned by `GET /api/v1/me/gateways`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanGateway {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub owner_user_id: String,
    #[serde(default)]
    pub owner_handle: Option<String>,
    #[serde(default)]
    pub owner_name: Option<String>,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub host_online: bool,
    #[serde(default)]
    pub shared: bool,
    #[serde(default)]
    pub online_count: u32,
    #[serde(default = "default_max_devices")]
    pub max_devices: u32,
    #[serde(default)]
    pub rev: u32,
}

fn default_max_devices() -> u32 {
    32
}

#[derive(Deserialize)]
struct GatewaysReply {
    #[serde(default)]
    gateways: Vec<LanGateway>,
}

impl Device {
    fn bearer_headers(&self) -> Result<Vec<(String, String)>, Error> {
        let token = self
            .session_token()
            .ok_or_else(|| Error::Other("not signed in".into()))?;
        Ok(vec![("authorization".into(), format!("Bearer {token}"))])
    }

    /// Lists all Virtual LAN Gateways owned by, joined by, or invited for this account.
    pub fn list_gateways(&self) -> Result<Vec<LanGateway>, Error> {
        let headers = self.bearer_headers()?;
        let url = format!("{}/api/v1/me/gateways", self.official());
        let bytes = Self::official_request(reqwest::Method::GET, &url, headers, None)?;
        let reply: GatewaysReply = serde_json::from_slice(&bytes).map_err(other)?;
        Ok(reply.gateways)
    }

    /// Submits an 8-character join code to apply to a friend's Virtual LAN Gateway.
    pub fn apply_gateway_code(&self, join_code: &str) -> Result<(), Error> {
        let headers = self.bearer_headers()?;
        let url = format!("{}/api/v1/gateways/apply", self.official());
        let body = serde_json::json!({ "join_code": join_code.trim() }).to_string();
        let _ = Self::official_request(reqwest::Method::POST, &url, headers, Some(body))?;
        Ok(())
    }

    /// Accepts an invitation to `gateway_id` for the signed-in account.
    pub fn approve_gateway_member(&self, gateway_id: &str, user_id: &str) -> Result<(), Error> {
        let headers = self.bearer_headers()?;
        let url = format!(
            "{}/api/v1/gateways/{}/members/{}/approve",
            self.official(),
            gateway_id,
            user_id
        );
        let _ = Self::official_request(reqwest::Method::POST, &url, headers, None)?;
        Ok(())
    }

    /// Leaves `gateway_id` or declines a pending invitation.
    pub fn remove_gateway_member(&self, gateway_id: &str, user_id: &str) -> Result<(), Error> {
        let headers = self.bearer_headers()?;
        let url = format!(
            "{}/api/v1/gateways/{}/members/{}",
            self.official(),
            gateway_id,
            user_id
        );
        let _ = Self::official_request(reqwest::Method::DELETE, &url, headers, None)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_device_id_is_made_once_and_kept() {
        let dir = gizlet_base::testing::temp("store-device-id");
        let device = Device::new(&dir);
        let id = device.id().unwrap();
        assert!(is_device_id(&id), "{id}");
        assert_eq!(device.id().unwrap(), id);
        assert_eq!(Device::new(&dir).id().unwrap(), id);
        fs::write(device.id_path(), "short").unwrap();
        let made = device.id().unwrap();
        assert!(is_device_id(&made) && made != id);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_device_id_asked_for_at_once_is_one_id() {
        let dir = gizlet_base::testing::temp("store-device-id-race");
        let device = Device::new(&dir);
        let ids: Vec<String> = (0..8)
            .map(|_| {
                let device = device.clone();
                std::thread::spawn(move || device.id().unwrap())
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|t| t.join().unwrap())
            .collect();
        assert!(ids.iter().all(|id| *id == ids[0]), "{ids:?}");
        assert_eq!(device.id().unwrap(), ids[0]);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn signing_out_forgets_the_session_at_once_and_spares_a_newer_one() {
        let dir = gizlet_base::testing::temp("store-detach");
        let device = Device::new(&dir);
        let account = Account { origin: "https://gizlet.io".into(), name: "Mae".into(), email: "mae@example.com".into(), user_id: "u-mae".into(), expires_at: None };
        device.keep_session("old.session").unwrap();
        gizlet_base::write_atomic(&device.account_path(), &serde_json::to_vec(&account).unwrap()).unwrap();
        Identity::ensure(&dir, "gizlet-a1b2").unwrap();
        device.detach_session();
        assert_eq!(device.account(), None);
        assert!(Identity::load(&dir).is_none(), "no ticket names the handheld any more");
        assert!(!device.session_path().exists());
        let ending: Vec<_> = fs::read_dir(&device.dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.ends_with(".ending")).collect();
        assert_eq!(ending.len(), 1, "{ending:?}");
        assert_eq!(fs::read_to_string(device.dir.join(&ending[0])).unwrap(), "authorization: Bearer old.session\n");
        // A sign-in while the old session ends keeps its own.
        device.keep_session("new.session").unwrap();
        assert_eq!(fs::read_to_string(device.session_path()).unwrap(), "authorization: Bearer new.session\n");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn reads_the_sites_times() {
        assert_eq!(unix_time("1970-01-01T00:00:00.000Z"), Some(0));
        assert_eq!(unix_time("2026-12-10T08:00:00.000Z"), Some(1_796_889_600));
        assert_eq!(unix_time("2024-02-29T23:59:59Z"), Some(1_709_251_199));
        assert_eq!(unix_time("2026-12-10 08:00:00"), None);
        assert_eq!(unix_time("2026-13-10T08:00:00.000Z"), None);
    }

    #[test]
    fn a_session_past_its_end_is_not_used() {
        let dir = gizlet_base::testing::temp("store-expired");
        let device = Device::new(&dir);
        device.keep_session("old.session").unwrap();
        let mut account = Account { origin: "https://gizlet.io".into(), name: "Mae".into(), email: "mae@example.com".into(), user_id: "u-mae".into(), expires_at: Some(unix_now() - 1) };
        gizlet_base::write_atomic(&device.account_path(), &serde_json::to_vec(&account).unwrap()).unwrap();
        assert_eq!(device.account(), None);
        let mut c = Command::new("curl");
        device.identify(&mut c, "https://gizlet.io/assets/a.gzl", "https://gizlet.io");
        assert!(!c.get_args().any(|a| a.to_string_lossy().starts_with('@')), "no session on downloads");
        account.expires_at = Some(unix_now() + 3600);
        gizlet_base::write_atomic(&device.account_path(), &serde_json::to_vec(&account).unwrap()).unwrap();
        assert_eq!(device.account(), Some(account));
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
    fn credentials_go_only_to_the_current_site_and_follow_no_redirect() {
        let dir = gizlet_base::testing::temp("store-identify");
        let device = Device::new(&dir);
        let args = |url: &str| {
            let mut c = Command::new("curl");
            let carried = device.identify(&mut c, url, "https://gizlet.io");
            assert_eq!(carried, c.get_args().len() > 0);
            c.get_args().map(|a| a.to_string_lossy().into_owned()).collect::<Vec<_>>()
        };
        let id = device.id().unwrap();
        let named = vec!["--max-redirs".to_string(), "0".into(), "-H".into(), format!("x-gizlet-device: {id}")];
        assert_eq!(args("https://gizlet.io/assets/a.gzl"), named);

        device.keep_session("abc.def").unwrap();
        let account = Account { origin: "https://gizlet.io".into(), name: "Mae".into(), email: "mae@example.com".into(), user_id: "u-mae".into(), expires_at: None };
        gizlet_base::write_atomic(&device.account_path(), &serde_json::to_vec(&account).unwrap()).unwrap();
        assert_eq!(device.account(), Some(account));
        let session = format!("@{}", device.session_path().display());
        assert_eq!(args("https://gizlet.io/assets/a.gzl"), [named.clone(), vec!["-H".into(), session]].concat());
        assert!(args("https://github.com/a/b/releases/download/v1/a.gzl").is_empty());
        assert!(args("https://gizlet.io.example/assets/a.gzl").is_empty());
        assert!(args("http://gizlet.io/assets/a.gzl").is_empty());
        assert_eq!(fs::read_to_string(device.session_path()).unwrap(), "authorization: Bearer abc.def\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(device.session_path()).unwrap().permissions().mode() & 0o777, 0o600);
        }
        assert!(device.keep_session("a b").is_err());
        assert!(device.keep_session("a\nx-other: 1").is_err());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn reads_device_codes() {
        let code: DeviceCode = serde_json::from_str(r#"{"device_code":"d","user_code":"GHVKF9WT","verification_uri":"https://gizlet.io/device","verification_uri_complete":"https://gizlet.io/device?user_code=GHVKF9WT","expires_in":900}"#).unwrap();
        assert_eq!(code.interval, 5);
        assert_eq!(code.address(), "gizlet.io/device");
        assert_eq!(code.qr_url(), "https://gizlet.io/device?user_code=GHVKF9WT");

        let fallback: DeviceCode = serde_json::from_str(r#"{"device_code":"d","user_code":"ABCD2345","verification_uri":"https://gizlet.io/device","expires_in":900}"#).unwrap();
        assert_eq!(fallback.qr_url(), "https://gizlet.io/device?user_code=ABCD2345");
    }

    #[test]
    fn the_device_says_how_computers_reach_it() {
        let info = DeviceInfo { name: Some("gizlet-a1b2".into()), model: Some("R36S".into()), os_version: Some("0.6.0".into()), lan: None };
        assert_eq!(serde_json::to_string(&info).unwrap(), r#"{"name":"gizlet-a1b2","model":"R36S","os_version":"0.6.0","lan":null}"#);
        let lan = LanReport { key: "ab".repeat(32), host: "gizlet-a1b2".into(), addresses: vec!["10.0.8.23".into()], access: true };
        let info = DeviceInfo { lan: Some(lan), ..info };
        let json: serde_json::Value = serde_json::to_value(&info).unwrap();
        assert_eq!(json["lan"], serde_json::json!({ "key": "ab".repeat(32), "host": "gizlet-a1b2", "addresses": ["10.0.8.23"], "access": true }));
        // An account kept by a Launcher before Wi-Fi Access has no id yet.
        let old: Account = serde_json::from_str(r#"{"origin":"https://gizlet.io","name":"Mae","email":"mae@example.com"}"#).unwrap();
        assert_eq!(old.user_id, "");
    }
}
