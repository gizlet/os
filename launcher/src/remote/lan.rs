//! Wi-Fi Access: who may use the handheld's web page and API over the network.
//!
//! Only the account the handheld is signed in to may. gizlet.io knows which
//! handheld belongs to whom, so it signs a short ticket for a computer or a
//! browser of the same account, and the handheld checks the ticket itself,
//! with no network of its own:
//!
//! - The handheld's **LAN key** is an ECDSA P-256 key with a self-signed
//!   certificate, made when it signs in and deleted when it signs out
//!   (`<prefix>/device/store/lan-key`, owner only). It tells gizlet.io the
//!   SHA-256 of the key's SubjectPublicKeyInfo ([`Identity::key`]), and
//!   computers accept the handheld's HTTPS only with that key.
//! - A **ticket** is an EdDSA JWT that gizlet.io signs: `sub` the account,
//!   `aud` the handheld's key, `nonce` one the handheld gave out, `client`
//!   what asks. The handheld trusts its built-in key, the keys gizlet.io
//!   lists at `/api/v1/lan/keys` (kept in `<prefix>/device/store/lan-keys.json`),
//!   and keys root added to `<prefix>/device/settings/lan-keys.json` for
//!   development and tests.
//! - A **nonce** is good once, for [`NONCE_LIFE`] by the monotonic clock (the
//!   handheld's wall clock may be wrong until it has synced), and only from
//!   the address that asked for it: a ticket and cookie copied off the
//!   network cannot be redeemed from elsewhere.
//! - A **session** is 32 random bytes the handheld keeps in memory for
//!   [`SESSION_LIFE`]: a bearer token over HTTPS for computers, an `HttpOnly`
//!   cookie over HTTP for browsers. It is good only from the address it was
//!   opened from: a cookie goes to every port of the handheld's address, so
//!   another web server there could otherwise use it.
//!
//! Browsers are served over plain HTTP: a browser cannot check the
//! handheld's self-signed certificate against the key gizlet.io lists, and
//! gizlet.io sends a browser back only to an `http://` address of the
//! handheld. Someone on the same network who sees the traffic still cannot
//! use a browser's cookie from another address; one who can take over the
//! browser's address could, as on any HTTP page, for at most the session's
//! 12 hours. Computers, which can check the key, use HTTPS only, and their
//! tokens never travel in the clear.

use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine as _;
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{EcdsaKeyPair, KeyPair, UnparsedPublicKey, ECDSA_P256_SHA256_ASN1_SIGNING, ED25519};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use crate::network::BootInstant;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// How long a nonce the handheld gave out may come back in a ticket.
pub const NONCE_LIFE: Duration = Duration::from_secs(120);
/// How many nonces may wait at once; the oldest goes first.
const MAX_NONCES: usize = 64;
/// How long a computer or browser stays connected.
pub const SESSION_LIFE: Duration = Duration::from_secs(12 * 3600);
/// How many computers and browsers may be connected at once; the least recently used goes first.
const MAX_SESSIONS: usize = 32;

/// gizlet.io's production ticket key (RFC 8037 OKP, Ed25519), by its RFC 7638 thumbprint.
const BUILT_IN_KID: &str = "Qws6A0BSw_UuSe1oKN6OgxX5DnTKCmy7InBbReAl6Fs";
const BUILT_IN_X: &str = "QcMsfXrEyg2hc5eE5E4PpS4lCk1vR6n5A9SoqAti3pk";

/// The cookie a browser's session is kept in, and the one that holds its sign-in's nonce meanwhile.
pub const SESSION_COOKIE: &str = "gizlet_lan";
pub const PENDING_COOKIE: &str = "gizlet_lan_pending";

fn store_dir(prefix: &Path) -> PathBuf {
    prefix.join("device/store")
}

pub fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn random(n: usize) -> Vec<u8> {
    let mut out = vec![0u8; n];
    SystemRandom::new().fill(&mut out).expect("the system's random numbers");
    out
}

/// `n` random bytes, base64url without padding.
pub fn token(n: usize) -> String {
    URL_SAFE_NO_PAD.encode(random(n))
}

/// A name a handheld reports: letters, digits and `-`, 1 to 63 of them.
pub fn valid_host(host: &str) -> bool {
    (1..=63).contains(&host.len()) && host.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// One line of at most 64 characters, as a name shown to people.
pub fn one_line(text: &str) -> String {
    let text: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    text.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(64).collect()
}

// ---------- the LAN key and its certificate ----------

/// The handheld's LAN key and its self-signed certificate.
#[derive(Clone)]
pub struct Identity {
    pkcs8: Vec<u8>,
    cert: Vec<u8>,
    spki: Vec<u8>,
}

#[derive(Serialize, Deserialize)]
struct Saved {
    pkcs8: String,
    cert: String,
}

impl Identity {
    pub fn path(prefix: &Path) -> PathBuf {
        store_dir(prefix).join("lan-key")
    }

    /// A new key, with a certificate naming `host` (`CN=host`, `DNS:host.local`).
    pub fn generate(host: &str) -> Result<Identity, String> {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).map_err(|_| "cannot make a LAN key".to_string())?;
        Identity::from_parts(pkcs8.as_ref().to_vec(), None, host)
    }

    fn from_parts(pkcs8: Vec<u8>, cert: Option<Vec<u8>>, host: &str) -> Result<Identity, String> {
        let rng = SystemRandom::new();
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &pkcs8, &rng).map_err(|_| "the LAN key cannot be read".to_string())?;
        let spki = spki(pair.public_key().as_ref());
        let cert = match cert {
            Some(cert) => cert,
            None => self_signed(&pair, &rng, &spki, host)?,
        };
        Ok(Identity { pkcs8, cert, spki })
    }

    /// What gizlet.io and computers know the handheld by: the SHA-256 of
    /// its key's SubjectPublicKeyInfo (DER), in lowercase hex.
    pub fn key(&self) -> String {
        hex(ring::digest::digest(&ring::digest::SHA256, &self.spki).as_ref())
    }

    pub fn cert(&self) -> &[u8] {
        &self.cert
    }

    pub fn pkcs8(&self) -> &[u8] {
        &self.pkcs8
    }

    /// The saved key, if there is one that can be read.
    pub fn load(prefix: &Path) -> Option<Identity> {
        let saved: Saved = serde_json::from_slice(&std::fs::read(Self::path(prefix)).ok()?).ok()?;
        let pkcs8 = STANDARD.decode(saved.pkcs8).ok()?;
        let cert = STANDARD.decode(saved.cert).ok()?;
        Identity::from_parts(pkcs8, Some(cert), "").ok()
    }

    fn save(&self, prefix: &Path) -> std::io::Result<()> {
        let saved = Saved { pkcs8: STANDARD.encode(&self.pkcs8), cert: STANDARD.encode(&self.cert) };
        write_private(&Self::path(prefix), &serde_json::to_vec(&saved)?)
    }

    /// A new key in place of any other, as at sign-in.
    pub fn renew(prefix: &Path, host: &str) -> Result<Identity, String> {
        let _lock = lock(prefix)?;
        let identity = Identity::generate(host)?;
        identity.save(prefix).map_err(|e| format!("{}: {e}", Self::path(prefix).display()))?;
        Ok(identity)
    }

    /// The saved key, made now if there is none, as for a handheld that was
    /// signed in before it had one.
    pub fn ensure(prefix: &Path, host: &str) -> Result<Identity, String> {
        if let Some(identity) = Identity::load(prefix) {
            return Ok(identity);
        }
        let _lock = lock(prefix)?;
        if let Some(identity) = Identity::load(prefix) {
            return Ok(identity);
        }
        let identity = Identity::generate(host)?;
        identity.save(prefix).map_err(|e| format!("{}: {e}", Self::path(prefix).display()))?;
        Ok(identity)
    }

    /// Forgets the key, as at sign-out: no ticket names this handheld any more.
    pub fn remove(prefix: &Path) {
        let _ = std::fs::remove_file(Self::path(prefix));
    }
}

fn lock(prefix: &Path) -> Result<std::fs::File, String> {
    let dir = store_dir(prefix);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let lock = std::fs::File::options().create(true).truncate(false).write(true).open(dir.join(".lan-key.lock")).map_err(|e| e.to_string())?;
    lock.lock().map_err(|e| e.to_string())?;
    Ok(lock)
}

/// Writes a file only its owner can read, replacing it whole.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    std::fs::rename(&tmp, path)
}

/// DER: a tag, its length and its content.
fn tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let n = content.len();
    let mut out = vec![tag];
    if n < 0x80 {
        out.push(n as u8);
    } else if n < 0x100 {
        out.extend([0x81, n as u8]);
    } else {
        out.extend([0x82, (n >> 8) as u8, n as u8]);
    }
    out.extend_from_slice(content);
    out
}

fn seq(parts: &[&[u8]]) -> Vec<u8> {
    tlv(0x30, &parts.concat())
}

const OID_EC_PUBLIC_KEY: &[u8] = &[0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
const OID_P256: &[u8] = &[0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];
const OID_ECDSA_SHA256: &[u8] = &[0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02];
const OID_COMMON_NAME: &[u8] = &[0x06, 0x03, 0x55, 0x04, 0x03];
const OID_SUBJECT_ALT_NAME: &[u8] = &[0x06, 0x03, 0x55, 0x1d, 0x11];

/// The SubjectPublicKeyInfo of a P-256 public key (an uncompressed point).
fn spki(point: &[u8]) -> Vec<u8> {
    let algorithm = seq(&[OID_EC_PUBLIC_KEY, OID_P256]);
    seq(&[&algorithm, &tlv(0x03, &[&[0u8][..], point].concat())])
}

/// A self-signed X.509 v3 certificate for the key: valid from 2000 to 9999,
/// so a clock that is wrong does not matter; computers check its key alone.
fn self_signed(pair: &EcdsaKeyPair, rng: &SystemRandom, spki: &[u8], host: &str) -> Result<Vec<u8>, String> {
    let host = if valid_host(host) { host.to_ascii_lowercase() } else { "gizlet".to_string() };
    let mut serial = [0u8; 16];
    rng.fill(&mut serial).map_err(|_| "no random numbers".to_string())?;
    serial[0] = (serial[0] & 0x7f) | 0x40;
    let algorithm = seq(&[OID_ECDSA_SHA256]);
    let name = seq(&[&tlv(0x31, &seq(&[OID_COMMON_NAME, &tlv(0x0c, host.as_bytes())]))]);
    let validity = seq(&[&tlv(0x17, b"000101000000Z"), &tlv(0x18, b"99991231235959Z")]);
    let alt_names = seq(&[&tlv(0x82, format!("{host}.local").as_bytes())]);
    let extensions = tlv(0xa3, &seq(&[&seq(&[OID_SUBJECT_ALT_NAME, &tlv(0x04, &alt_names)])]));
    let tbs = seq(&[&tlv(0xa0, &tlv(0x02, &[2])), &tlv(0x02, &serial), &algorithm, &name, &validity, &name, spki, &extensions]);
    let signature = pair.sign(rng, &tbs).map_err(|_| "cannot sign the certificate".to_string())?;
    Ok(seq(&[&tbs, &algorithm, &tlv(0x03, &[&[0u8][..], signature.as_ref()].concat())]))
}

// ---------- tickets ----------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClientKind {
    /// The macOS and Windows Launchers and the gizlet CLI, over HTTPS.
    Desktop,
    /// A web browser, over HTTP.
    Browser,
}

/// What a ticket says is asking: a computer by its name, or a browser by what it is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Client {
    pub kind: ClientKind,
    #[serde(default)]
    pub name: String,
}

/// A ticket whose signature checked out; who it is for is still to check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ticket {
    pub sub: String,
    pub aud: String,
    pub nonce: String,
    pub client: Client,
}

/// Why a request was refused: its `code`, and what it means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// No session, or one that ended.
    Unauthorized,
    /// Not a ticket, or one signed by no key the handheld trusts.
    Ticket,
    /// A ticket for another handheld.
    Audience,
    /// A ticket for another account than the handheld's.
    Account,
    /// A nonce the handheld did not give out, already used, or too old.
    Nonce,
    /// A computer's ticket over HTTP, or a browser's without its sign-in cookie.
    Client,
    /// The handheld does not know its account yet: it has not reached gizlet.io since it signed in.
    Unknown,
    /// A browser, while Browser Access is off.
    BrowsersOff,
}

impl Refused {
    pub fn code(self) -> &'static str {
        match self {
            Refused::Unauthorized => "unauthorized",
            Refused::Ticket => "ticket",
            Refused::Audience => "audience",
            Refused::Account => "account",
            Refused::Nonce => "nonce",
            Refused::Client => "client",
            Refused::Unknown => "unknown_account",
            Refused::BrowsersOff => "browsers_off",
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            Refused::Unauthorized => "sign in with the Gizlet account this handheld is signed in to",
            Refused::Ticket => "the ticket is not one gizlet.io signed",
            Refused::Audience => "the ticket is for another handheld",
            Refused::Account => "the ticket is for another Gizlet account",
            Refused::Nonce => "the ticket's nonce is unknown, used or too old: ask for a new one",
            Refused::Client => "this kind of client signs in another way",
            Refused::Unknown => "the handheld has not reached gizlet.io since it signed in: try again in a moment",
            Refused::BrowsersOff => "Browser Access is off: turn it on in the handheld's Settings → Remote Connection",
        }
    }
}

/// The keys tickets may be signed with: gizlet.io's built-in one, the ones
/// the site lists, and any root added for development.
#[derive(Clone, Debug, Default)]
pub struct TrustedKeys(Vec<(String, [u8; 32])>);

impl TrustedKeys {
    pub fn site_path(prefix: &Path) -> PathBuf {
        store_dir(prefix).join("lan-keys.json")
    }

    pub fn extra_path(prefix: &Path) -> PathBuf {
        prefix.join("device/settings/lan-keys.json")
    }

    pub fn built_in() -> TrustedKeys {
        let mut keys = TrustedKeys::default();
        if let Ok(x) = URL_SAFE_NO_PAD.decode(BUILT_IN_X) {
            if let Ok(x) = <[u8; 32]>::try_from(x.as_slice()) {
                keys.0.push((BUILT_IN_KID.to_string(), x));
            }
        }
        keys
    }

    pub fn load(prefix: &Path) -> TrustedKeys {
        let mut keys = TrustedKeys::built_in();
        for path in [Self::site_path(prefix), Self::extra_path(prefix)] {
            if let Ok(bytes) = std::fs::read(path) {
                for key in Self::parse(&bytes) {
                    if !keys.0.contains(&key) {
                        keys.0.push(key);
                    }
                }
            }
        }
        keys
    }

    /// The Ed25519 keys of a JWK Set (`{"keys": [...]}`); others are left out.
    pub fn parse(bytes: &[u8]) -> Vec<(String, [u8; 32])> {
        #[derive(Deserialize)]
        struct Set {
            keys: Vec<Jwk>,
        }
        #[derive(Deserialize)]
        struct Jwk {
            #[serde(default)]
            kty: String,
            #[serde(default)]
            crv: String,
            #[serde(default)]
            x: String,
            #[serde(default)]
            kid: String,
        }
        let Ok(set) = serde_json::from_slice::<Set>(bytes) else { return Vec::new() };
        set.keys
            .into_iter()
            .filter(|k| k.kty == "OKP" && k.crv == "Ed25519")
            .filter_map(|k| Some((k.kid, <[u8; 32]>::try_from(URL_SAFE_NO_PAD.decode(k.x).ok()?.as_slice()).ok()?)))
            .collect()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    #[cfg(test)]
    pub fn with(mut self, kid: &str, x: [u8; 32]) -> TrustedKeys {
        self.0.push((kid.to_string(), x));
        self
    }
}

/// Reads a ticket: its signature must check out with a trusted key, `alg`
/// must be EdDSA, and it must say who it is for, its nonce and what asks.
/// Its times are not read: the nonce says it is new, and the handheld's
/// clock may be wrong.
pub fn read_ticket(jwt: &str, keys: &TrustedKeys) -> Result<Ticket, Refused> {
    #[derive(Deserialize)]
    struct Header {
        alg: String,
        #[serde(default)]
        kid: Option<String>,
    }
    #[derive(Deserialize)]
    struct Claims {
        sub: String,
        aud: String,
        nonce: String,
        client: Client,
    }
    let jwt = jwt.trim();
    let mut parts = jwt.split('.');
    let (Some(head), Some(body), Some(sig), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else { return Err(Refused::Ticket) };
    let header: Header = URL_SAFE_NO_PAD.decode(head).ok().and_then(|b| serde_json::from_slice(&b).ok()).ok_or(Refused::Ticket)?;
    if header.alg != "EdDSA" {
        return Err(Refused::Ticket);
    }
    let signature = URL_SAFE_NO_PAD.decode(sig).map_err(|_| Refused::Ticket)?;
    let signed = &jwt.as_bytes()[..head.len() + 1 + body.len()];
    let good = keys
        .0
        .iter()
        .filter(|(kid, _)| header.kid.as_deref().is_none_or(|wanted| wanted == kid))
        .any(|(_, x)| UnparsedPublicKey::new(&ED25519, x).verify(signed, &signature).is_ok());
    if !good {
        return Err(Refused::Ticket);
    }
    let claims: Claims = URL_SAFE_NO_PAD.decode(body).ok().and_then(|b| serde_json::from_slice(&b).ok()).ok_or(Refused::Ticket)?;
    if claims.sub.is_empty() || claims.aud.is_empty() || claims.nonce.is_empty() {
        return Err(Refused::Ticket);
    }
    let client = Client { kind: claims.client.kind, name: one_line(&claims.client.name) };
    Ok(Ticket { sub: claims.sub, aud: claims.aud, nonce: claims.nonce, client })
}

// ---------- nonces ----------

/// The nonces given out and not used yet, with the address each went to.
#[derive(Default)]
pub struct Nonces(VecDeque<(String, String, BootInstant)>);

impl Nonces {
    /// A new nonce for the client at `address`.
    pub fn issue(&mut self, address: &str, now: BootInstant) -> String {
        self.expire(now);
        while self.0.len() >= MAX_NONCES {
            self.0.pop_front();
        }
        let nonce = token(16);
        self.0.push_back((nonce.clone(), address.to_string(), now));
        nonce
    }

    /// Whether `nonce` went to `address` and has not run out; it cannot be
    /// used again. Asked from another address, it stays for its own.
    pub fn take(&mut self, nonce: &str, address: &str, now: BootInstant) -> bool {
        self.expire(now);
        match self.0.iter().position(|(n, a, _)| n == nonce && a == address) {
            Some(i) => {
                self.0.remove(i);
                true
            }
            None => false,
        }
    }

    pub fn expire(&mut self, now: BootInstant) {
        self.0.retain(|(_, _, at)| now.saturating_duration_since(*at) < NONCE_LIFE);
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

// ---------- sessions ----------

/// A computer or browser connected now.
#[derive(Clone, Debug)]
pub struct Session {
    /// What the Launcher names it by: not the token, which only the client has.
    pub id: String,
    pub client: Client,
    pub address: String,
    pub since: u64,
    pub last: u64,
    expires: BootInstant,
    /// Turns true when the session ends, so answers still streaming to it stop.
    ended: Arc<tokio::sync::watch::Sender<bool>>,
}

impl Session {
    /// What streams to this session watches: true once it ended. The
    /// sender goes with the session too, which also tells a receiver.
    pub fn ended(&self) -> tokio::sync::watch::Receiver<bool> {
        self.ended.subscribe()
    }

    fn end(&self) {
        let _ = self.ended.send(true);
    }
}

/// A connected client, as `/run/gizlet/remote-clients.json` lists it for the Launcher.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientInfo {
    pub id: String,
    pub kind: ClientKind,
    pub name: String,
    pub address: String,
    /// When it connected, and when it last asked for something (Unix seconds).
    pub since: u64,
    pub last: u64,
}

impl ClientInfo {
    /// How the handheld lists it: a computer by its name, a browser by what it is and where.
    pub fn label(&self) -> String {
        match self.kind {
            ClientKind::Desktop if !self.name.is_empty() => self.name.clone(),
            _ if self.name.is_empty() => self.address.clone(),
            _ => format!("{} · {}", self.name, self.address),
        }
    }
}

#[derive(Default)]
pub struct Sessions {
    by_token: HashMap<String, Session>,
    /// The list changed since the Launcher was last told.
    pub changed: bool,
}

/// How often a session's last request is noted, so a client that keeps
/// asking does not rewrite the list each time.
const LAST_STEP: u64 = 5;

impl Sessions {
    /// A new session for `client` at `address`: its token.
    pub fn open(&mut self, client: Client, address: &str, now: BootInstant) -> String {
        self.expire(now);
        while self.by_token.len() >= MAX_SESSIONS {
            let oldest = self.by_token.iter().min_by_key(|(_, s)| s.last).map(|(t, _)| t.clone());
            match oldest {
                Some(token) => self.by_token.remove(&token),
                None => break,
            };
        }
        let token = token(32);
        let id = hex(&ring::digest::digest(&ring::digest::SHA256, token.as_bytes()).as_ref()[..8]);
        let at = unix_now();
        let ended = Arc::new(tokio::sync::watch::channel(false).0);
        self.by_token.insert(token.clone(), Session { id, client, address: address.to_string(), since: at, last: at, expires: now + SESSION_LIFE, ended });
        self.changed = true;
        token
    }

    /// The session of `token` for a client of this `kind` at `address`, noted as used now.
    pub fn check(&mut self, token: &str, kind: ClientKind, address: &str, now: BootInstant) -> Option<Session> {
        let session = self.by_token.get_mut(token)?;
        if now >= session.expires {
            session.end();
            self.by_token.remove(token);
            self.changed = true;
            return None;
        }
        if session.client.kind != kind || session.address != address {
            return None;
        }
        let at = unix_now();
        if at >= session.last + LAST_STEP {
            session.last = at;
            self.changed = true;
        }
        Some(session.clone())
    }

    /// How long the session of `token` has left.
    pub fn left(&self, token: &str, now: BootInstant) -> Duration {
        self.by_token.get(token).map(|s| s.expires.saturating_duration_since(now)).unwrap_or_default()
    }

    pub fn end(&mut self, token: &str) -> bool {
        self.end_where(|t, _| t == token)
    }

    /// Ends every session of this kind of client, as when Browser Access goes off.
    pub fn end_kind(&mut self, kind: ClientKind) -> bool {
        self.end_where(|_, s| s.client.kind == kind)
    }

    /// Ends the session the Launcher knows by `id`.
    pub fn end_id(&mut self, id: &str) -> bool {
        self.end_where(|_, s| s.id == id)
    }

    pub fn clear(&mut self) {
        self.end_where(|_, _| true);
    }

    pub fn expire(&mut self, now: BootInstant) {
        self.end_where(|_, s| now >= s.expires);
    }

    /// Ends the sessions `ending` picks; what streams to them stops.
    fn end_where(&mut self, ending: impl Fn(&str, &Session) -> bool) -> bool {
        let before = self.by_token.len();
        self.by_token.retain(|token, session| {
            let ends = ending(token, session);
            if ends {
                session.end();
            }
            !ends
        });
        let ended = self.by_token.len() != before;
        self.changed |= ended;
        ended
    }

    /// The clients, most recently used first.
    pub fn list(&self) -> Vec<ClientInfo> {
        let mut list: Vec<ClientInfo> = self
            .by_token
            .values()
            .map(|s| ClientInfo { id: s.id.clone(), kind: s.client.kind, name: s.client.name.clone(), address: s.address.clone(), since: s.since, last: s.last })
            .collect();
        list.sort_by(|a, b| b.last.cmp(&a.last).then(b.since.cmp(&a.since)).then(a.id.cmp(&b.id)));
        list
    }

    pub fn len(&self) -> usize {
        self.by_token.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_token.is_empty()
    }
}

/// A cookie's value from a `Cookie` header.
pub fn cookie<'a>(header: &'a str, name: &str) -> Option<&'a str> {
    header.split(';').filter_map(|pair| pair.trim().split_once('=')).find(|(n, _)| *n == name).map(|(_, v)| v.trim())
}

/// A browser's name from its `User-Agent`, for the handheld's list: "Safari", "Chrome", …
pub fn browser_name(agent: &str) -> &'static str {
    if agent.contains("Edg/") {
        "Edge"
    } else if agent.contains("Firefox/") {
        "Firefox"
    } else if agent.contains("Chrome/") || agent.contains("CriOS/") {
        "Chrome"
    } else if agent.contains("Safari/") {
        "Safari"
    } else {
        "Browser"
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use ring::signature::Ed25519KeyPair;

    /// A ticket signer for tests, as gizlet.io signs them.
    pub struct Signer {
        pair: Ed25519KeyPair,
        pub kid: String,
    }

    impl Signer {
        pub fn new(kid: &str) -> Signer {
            let rng = SystemRandom::new();
            let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
            Signer { pair: Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap(), kid: kid.to_string() }
        }

        pub fn public(&self) -> [u8; 32] {
            <[u8; 32]>::try_from(self.pair.public_key().as_ref()).unwrap()
        }

        /// A JWK Set with this key, as `/api/v1/lan/keys` answers.
        pub fn jwks(&self) -> String {
            serde_json::json!({ "keys": [{ "kty": "OKP", "crv": "Ed25519", "x": URL_SAFE_NO_PAD.encode(self.public()), "kid": self.kid, "alg": "EdDSA" }] }).to_string()
        }

        pub fn sign(&self, claims: &serde_json::Value) -> String {
            let head = URL_SAFE_NO_PAD.encode(serde_json::json!({ "alg": "EdDSA", "kid": self.kid, "typ": "JWT" }).to_string());
            let body = URL_SAFE_NO_PAD.encode(claims.to_string());
            let signed = format!("{head}.{body}");
            let sig = URL_SAFE_NO_PAD.encode(self.pair.sign(signed.as_bytes()));
            format!("{signed}.{sig}")
        }

        pub fn ticket(&self, sub: &str, aud: &str, nonce: &str, kind: &str, name: &str) -> String {
            self.sign(&serde_json::json!({
                "iss": "gizlet.io", "sub": sub, "aud": aud, "nonce": nonce,
                "client": { "kind": kind, "name": name }, "iat": 1_765_350_000u64, "exp": 1_765_350_120u64, "jti": "t",
            }))
        }
    }

    pub fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("gizlet-lan-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn the_built_in_key_is_gizlet_io_s() {
        let keys = TrustedKeys::built_in();
        assert_eq!(keys.len(), 1);
        // RFC 7638: the thumbprint of the key's required members, in order.
        let thumb = format!(r#"{{"crv":"Ed25519","kty":"OKP","x":"{BUILT_IN_X}"}}"#);
        assert_eq!(URL_SAFE_NO_PAD.encode(ring::digest::digest(&ring::digest::SHA256, thumb.as_bytes())), BUILT_IN_KID);
    }

    #[test]
    fn a_key_is_kept_owner_only_and_renewed_at_sign_in() {
        let prefix = temp("identity");
        assert!(Identity::load(&prefix).is_none());
        let made = Identity::ensure(&prefix, "gizlet-a1b2").unwrap();
        let key = made.key();
        assert_eq!(key.len(), 64);
        assert!(key.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
        assert_eq!(Identity::ensure(&prefix, "gizlet-a1b2").unwrap().key(), key, "kept");
        assert_eq!(Identity::load(&prefix).unwrap().cert(), made.cert());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(Identity::path(&prefix)).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let renewed = Identity::renew(&prefix, "gizlet-a1b2").unwrap();
        assert_ne!(renewed.key(), key);
        assert_eq!(Identity::load(&prefix).unwrap().key(), renewed.key());
        Identity::remove(&prefix);
        assert!(Identity::load(&prefix).is_none());
        let _ = std::fs::remove_dir_all(&prefix);
    }

    #[test]
    fn the_key_names_the_certificate_s_public_key() {
        let identity = Identity::generate("Gizlet-A1B2").unwrap();
        // The certificate holds the SubjectPublicKeyInfo whose SHA-256 is the key.
        let cert = identity.cert();
        assert!(cert.windows(identity.spki.len()).any(|w| w == identity.spki.as_slice()));
        assert_eq!(identity.spki.len(), 91, "P-256 SPKI");
        assert!(cert.windows(b"gizlet-a1b2.local".len()).any(|w| w == b"gizlet-a1b2.local"));
        // The same as openssl reads it, where openssl is here.
        let dir = temp("openssl");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("cert.der"), cert).unwrap();
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg("openssl x509 -inform der -in cert.der -noout -pubkey | openssl pkey -pubin -outform der | openssl dgst -sha256 -r")
            .current_dir(&dir)
            .output();
        let has_openssl = std::process::Command::new("openssl").arg("version").output().is_ok_and(|o| o.status.success());
        if has_openssl {
            let out = out.unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            let text = String::from_utf8_lossy(&out.stdout);
            assert_eq!(text.split_whitespace().next(), Some(identity.key().as_str()), "{text}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tickets_are_read_only_with_a_trusted_signature() {
        let signer = Signer::new("test");
        let keys = TrustedKeys::built_in().with("test", signer.public());
        let jwt = signer.ticket("user-1", "aud", "nonce-1", "desktop", "Mae's\nMacBook");
        let ticket = read_ticket(&jwt, &keys).unwrap();
        assert_eq!(ticket, Ticket { sub: "user-1".into(), aud: "aud".into(), nonce: "nonce-1".into(), client: Client { kind: ClientKind::Desktop, name: "Mae's MacBook".into() } });
        assert_eq!(read_ticket(&jwt, &TrustedKeys::built_in()), Err(Refused::Ticket), "an unknown key");
        let other = Signer::new("test");
        assert_eq!(read_ticket(&other.ticket("user-1", "aud", "n", "desktop", ""), &keys), Err(Refused::Ticket), "same kid, another key");
        // Anything changed after signing.
        let (signed, sig) = jwt.rsplit_once('.').unwrap();
        let (head, _) = signed.split_once('.').unwrap();
        let forged = URL_SAFE_NO_PAD.encode(r#"{"sub":"user-2","aud":"aud","nonce":"nonce-1","client":{"kind":"desktop"}}"#);
        assert_eq!(read_ticket(&format!("{head}.{forged}.{sig}"), &keys), Err(Refused::Ticket));
        // Not EdDSA, or not a JWT.
        let none = URL_SAFE_NO_PAD.encode(r#"{"alg":"none"}"#);
        assert_eq!(read_ticket(&format!("{none}.{}.", signed.split_once('.').unwrap().1), &keys), Err(Refused::Ticket));
        for junk in ["", "a.b", "a.b.c.d", "...", "x.y.z"] {
            assert_eq!(read_ticket(junk, &keys), Err(Refused::Ticket), "{junk}");
        }
        assert_eq!(read_ticket(&signer.ticket("user-1", "aud", "n", "printer", ""), &keys), Err(Refused::Ticket), "an unknown client");
    }

    #[test]
    fn site_keys_and_keys_root_added_are_trusted() {
        let prefix = temp("keys");
        let (site, extra) = (Signer::new("site"), Signer::new("extra"));
        std::fs::create_dir_all(prefix.join("device/store")).unwrap();
        std::fs::create_dir_all(prefix.join("device/settings")).unwrap();
        std::fs::write(TrustedKeys::site_path(&prefix), site.jwks()).unwrap();
        std::fs::write(TrustedKeys::extra_path(&prefix), extra.jwks()).unwrap();
        let keys = TrustedKeys::load(&prefix);
        assert_eq!(keys.len(), 3);
        for signer in [&site, &extra] {
            assert!(read_ticket(&signer.ticket("u", "a", "n", "browser", "Safari"), &keys).is_ok());
        }
        assert!(TrustedKeys::parse(br#"{"keys":[{"kty":"RSA","n":"x"},{"kty":"OKP","crv":"X25519","x":"AAAA"}]}"#).is_empty());
        assert!(TrustedKeys::parse(b"not json").is_empty());
        let _ = std::fs::remove_dir_all(&prefix);
    }

    #[test]
    fn a_nonce_is_good_once_and_not_for_long() {
        let mut nonces = Nonces::default();
        let start = BootInstant::now();
        let here = "10.0.8.41";
        let a = nonces.issue(here, start);
        assert!(a.len() >= 22 && a.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'), "{a}");
        assert!(!nonces.take("made-up", here, start));
        assert!(!nonces.take(&a, "10.0.8.66", start), "copied to another address");
        assert!(nonces.take(&a, here, start), "still good where it went");
        assert!(!nonces.take(&a, here, start), "used");
        let b = nonces.issue(here, start);
        assert!(!nonces.take(&b, here, start + NONCE_LIFE), "too old");
        let first = nonces.issue(here, start);
        for _ in 0..MAX_NONCES {
            nonces.issue(here, start);
        }
        assert_eq!(nonces.len(), MAX_NONCES);
        assert!(!nonces.take(&first, here, start), "the oldest made room");
    }

    #[test]
    fn sessions_are_per_kind_and_end() {
        let mut sessions = Sessions::default();
        let now = BootInstant::now();
        let mac = Client { kind: ClientKind::Desktop, name: "Mae's MacBook".into() };
        let token = sessions.open(mac.clone(), "10.0.8.41", now);
        assert_eq!(token.len(), 43);
        assert!(sessions.check(&token, ClientKind::Desktop, "10.0.8.41", now).is_some());
        assert!(sessions.check(&token, ClientKind::Browser, "10.0.8.41", now).is_none(), "a computer's token is no browser's cookie");
        assert!(sessions.check(&token, ClientKind::Desktop, "127.0.0.1", now).is_none(), "good only from where it was opened");
        assert!(sessions.check("other", ClientKind::Desktop, "10.0.8.41", now).is_none());
        assert!(sessions.check(&token, ClientKind::Desktop, "10.0.8.41", now + SESSION_LIFE).is_none(), "ran out");
        assert!(sessions.is_empty());

        let token = sessions.open(mac, "10.0.8.41", now);
        let safari = sessions.open(Client { kind: ClientKind::Browser, name: "Safari".into() }, "10.0.8.42", now);
        let list = sessions.list();
        assert_eq!(list.len(), 2);
        let id = list.iter().find(|c| c.kind == ClientKind::Browser).unwrap().id.clone();
        assert_eq!(list.iter().find(|c| c.id == id).unwrap().label(), "Safari · 10.0.8.42");
        assert_eq!(list.iter().find(|c| c.id != id).unwrap().label(), "Mae's MacBook");
        assert!(!list.iter().any(|c| c.id == token || c.id == safari), "the list never holds a token");
        sessions.changed = false;
        let watching = sessions.check(&safari, ClientKind::Browser, "10.0.8.42", now).unwrap().ended();
        assert!(!*watching.borrow());
        assert!(sessions.end_id(&id));
        assert!(sessions.changed);
        assert!(*watching.borrow(), "what streams to it hears that it ended");
        assert!(sessions.check(&safari, ClientKind::Browser, "10.0.8.42", now).is_none());
        assert!(!sessions.end_kind(ClientKind::Browser), "no browser left");
        assert!(sessions.end_kind(ClientKind::Desktop));
        assert!(sessions.check(&token, ClientKind::Desktop, "10.0.8.41", now).is_none());
        assert!(sessions.is_empty());
    }

    #[test]
    fn cookies_names_and_lines() {
        assert_eq!(cookie("a=1; gizlet_lan=tok; b=2", SESSION_COOKIE), Some("tok"));
        assert_eq!(cookie("gizlet_lan_pending=n", SESSION_COOKIE), None);
        assert_eq!(cookie("gizlet_lan_pending=n", PENDING_COOKIE), Some("n"));
        assert_eq!(browser_name("Mozilla/5.0 (Macintosh) AppleWebKit/605.1.15 Version/18.0 Safari/605.1.15"), "Safari");
        assert_eq!(browser_name("Mozilla/5.0 Chrome/140.0 Safari/537.36"), "Chrome");
        assert_eq!(browser_name("Mozilla/5.0 Chrome/140.0 Safari/537.36 Edg/140.0"), "Edge");
        assert_eq!(one_line("  a\n b\tc  "), "a b c");
        assert_eq!(one_line(&"x".repeat(100)).len(), 64);
        assert!(valid_host("gizlet-a1b2") && !valid_host("") && !valid_host("a.b") && !valid_host(&"a".repeat(64)));
    }
}
