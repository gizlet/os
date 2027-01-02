//! Remote Connection's service end to end, as a computer's Launcher runs it:
//! `gizlet remote serve` on loopback with a scratch data root, and a fake
//! gizlet.io (`GIZLET_MIRROR`) that lists its ticket keys, knows the
//! account and hears what the device says of itself.
//!
//! Wi-Fi Access: nothing without a session, a browser signed in through the
//! site with its cookie, a computer over HTTPS pinned to the key the device
//! reported, tickets for another handheld, account or client, used twice or
//! unsigned refused, clients listed and disconnected, and a sign-out that
//! stops the service. Then, signed in: its status file, absolute paths and
//! links, an upload that loses its connection and goes on, ranges, a folder
//! as a zip, renaming, deleting, another page refused, installing and
//! uninstalling a package with the Launcher told, a service's controls, and
//! the unfinished upload deleted on SIGTERM.
#![cfg(all(unix, not(feature = "gizlet-os")))]

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use ring::signature::{Ed25519KeyPair, KeyPair};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The browser session every request of the file and program part carries.
static COOKIE: Mutex<Option<String>> = Mutex::new(None);

struct TestDir(PathBuf);

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Service {
    child: Child,
    port: u16,
    tls_port: u16,
}

impl Drop for Service {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Service {
    fn command(prefix: &Path, site: u16) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_gizlet-cli"));
        command
            .args(["remote", "serve"])
            .env("GIZLET_PREFIX", prefix)
            .env("GIZLET_MIRROR", format!("http://127.0.0.1:{site}"))
            .env("GIZLET_REMOTE_PORT", "0")
            .env("GIZLET_REMOTE_TLS_PORT", "0")
            .env("GIZLET_REMOTE_HOST", "127.0.0.1")
            .env("GIZLET_SESSION_LOG", prefix.join("session.log"));
        command
    }

    fn start(prefix: &Path, site: u16) -> Service {
        let child = Service::command(prefix, site).spawn().unwrap();
        // The service says where it listens once it does.
        let status = prefix.join("run/remote.json");
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let ports = std::fs::read(&status).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok()).and_then(|v| Some((v["port"].as_u64()?, v["tls_port"].as_u64()?)));
            if let Some((port, tls_port)) = ports {
                return Service { child, port: port as u16, tls_port: tls_port as u16 };
            }
            assert!(Instant::now() < deadline, "the service never wrote {}", status.display());
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Reply {
    fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).unwrap_or(serde_json::Value::Null)
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

/// One request on its own connection, with the browser session once there
/// is one; `cut` sends only that much of the body and hangs up.
fn request(port: u16, method: &str, path: &str, headers: &[(&str, &str)], body: &[u8], cut: Option<usize>) -> Option<Reply> {
    let cookie = COOKIE.lock().unwrap().clone();
    let mut all: Vec<(&str, &str)> = headers.to_vec();
    if let Some(cookie) = cookie.as_deref().filter(|_| !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("cookie"))) {
        all.push(("Cookie", cookie));
    }
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    exchange(&mut stream, port, method, path, &all, body, cut)
}

/// One request over HTTPS, accepting only the certificate whose key is `key`, as computers do.
#[allow(deprecated)]
fn https(port: u16, key: &str, method: &str, path: &str, headers: &[(&str, &str)], body: &[u8]) -> Result<Reply, String> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let verifier = Arc::new(Pinned { key: key.to_string(), provider: provider.clone() });
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    let name = rustls::pki_types::ServerName::IpAddress(std::net::Ipv4Addr::LOCALHOST.into());
    let connection = rustls::ClientConnection::new(Arc::new(config), name).unwrap();
    let socket = TcpStream::connect(("127.0.0.1", port)).unwrap();
    socket.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    let mut stream = rustls::StreamOwned::new(connection, socket);
    stream.conn.complete_io(&mut stream.sock).map_err(|e| e.to_string())?;
    Ok(exchange(&mut stream, port, method, path, headers, body, None).unwrap())
}

fn exchange(stream: &mut impl ReadWrite, port: u16, method: &str, path: &str, headers: &[(&str, &str)], body: &[u8], cut: Option<usize>) -> Option<Reply> {
    let mut head = format!("{method} {path} HTTP/1.1\r\nConnection: close\r\nContent-Length: {}\r\nX-Gizlet-Client: 1a2b\r\n", body.len());
    if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("host")) {
        head.push_str(&format!("Host: 127.0.0.1:{port}\r\n"));
    }
    for (k, v) in headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).unwrap();
    if let Some(cut) = cut {
        stream.write_all(&body[..cut]).unwrap();
        return None;
    }
    stream.write_all(body).unwrap();
    stream.flush().unwrap();
    let mut raw = Vec::new();
    // A TLS peer that closes without close_notify still sent the whole answer.
    let mut buf = [0u8; 64 * 1024];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => raw.extend_from_slice(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => panic!("reading the answer: {e}"),
        }
    }
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = String::from_utf8_lossy(&raw[..split]).into_owned();
    let mut body = raw[split + 4..].to_vec();
    let mut lines = head.lines();
    let status = lines.next().unwrap().split(' ').nth(1).unwrap().parse().unwrap();
    let headers: Vec<(String, String)> = lines.filter_map(|l| l.split_once(':')).map(|(k, v)| (k.trim().to_string(), v.trim().to_string())).collect();
    if headers.iter().any(|(k, v)| k.eq_ignore_ascii_case("transfer-encoding") && v.contains("chunked")) {
        body = dechunk(&body);
    }
    Some(Reply { status, headers, body })
}

fn dechunk(mut data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let end = data.windows(2).position(|w| w == b"\r\n").unwrap();
        let size = usize::from_str_radix(std::str::from_utf8(&data[..end]).unwrap().trim(), 16).unwrap();
        data = &data[end + 2..];
        if size == 0 {
            return out;
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size + 2..];
    }
}

trait ReadWrite: Read + Write {}
impl<T: Read + Write> ReadWrite for T {}

/// Accepts the certificate whose SubjectPublicKeyInfo hashes to the key the
/// handheld reported, and nothing else: no CA, no name, no dates.
#[derive(Debug)]
struct Pinned {
    key: String,
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl rustls::client::danger::ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        end_entity: &rustls::pki_types::CertificateDer<'_>,
        _: &[rustls::pki_types::CertificateDer<'_>],
        _: &rustls::pki_types::ServerName<'_>,
        _: &[u8],
        _: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        if sha256_hex(&spki_of(end_entity)) == self.key {
            Ok(rustls::client::danger::ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General("not the handheld's key".into()))
        }
    }

    fn verify_tls12_signature(&self, message: &[u8], cert: &rustls::pki_types::CertificateDer<'_>, dss: &rustls::DigitallySignedStruct) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn verify_tls13_signature(&self, message: &[u8], cert: &rustls::pki_types::CertificateDer<'_>, dss: &rustls::DigitallySignedStruct) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

/// A DER element: its tag, content and the rest after it.
fn der(data: &[u8]) -> (u8, &[u8], &[u8], &[u8]) {
    let (len, at) = if data[1] < 0x80 {
        (data[1] as usize, 2)
    } else {
        let n = (data[1] & 0x7f) as usize;
        (data[2..2 + n].iter().fold(0usize, |l, b| l << 8 | *b as usize), 2 + n)
    };
    (data[0], &data[at..at + len], &data[at + len..], &data[..at + len])
}

/// The SubjectPublicKeyInfo of an X.509 certificate, whole: the seventh field of its TBSCertificate.
fn spki_of(cert: &[u8]) -> Vec<u8> {
    let (_, certificate, _, _) = der(cert);
    let (_, mut tbs, _, _) = der(certificate);
    let mut fields = Vec::new();
    while !tbs.is_empty() {
        let (_, _, rest, whole) = der(tbs);
        fields.push(whole);
        tbs = rest;
    }
    fields[6].to_vec()
}

/// gizlet.io's ticket key, as the site signs tickets.
struct Signer {
    pair: Ed25519KeyPair,
    kid: String,
}

impl Signer {
    fn new(kid: &str) -> Signer {
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new()).unwrap();
        Signer { pair: Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap(), kid: kid.into() }
    }

    fn jwks(&self) -> String {
        serde_json::json!({ "keys": [{ "kty": "OKP", "crv": "Ed25519", "x": URL_SAFE_NO_PAD.encode(self.pair.public_key()), "kid": self.kid, "alg": "EdDSA", "use": "sig" }] }).to_string()
    }

    fn ticket(&self, sub: &str, aud: &str, nonce: &str, kind: &str, name: &str) -> String {
        let head = URL_SAFE_NO_PAD.encode(serde_json::json!({ "alg": "EdDSA", "kid": self.kid, "typ": "JWT" }).to_string());
        let claims = serde_json::json!({ "iss": "gizlet.io", "sub": sub, "aud": aud, "nonce": nonce, "client": { "kind": kind, "name": name }, "iat": 1, "exp": 2, "jti": "j" });
        let signed = format!("{head}.{}", URL_SAFE_NO_PAD.encode(claims.to_string()));
        format!("{signed}.{}", URL_SAFE_NO_PAD.encode(self.pair.sign(signed.as_bytes())))
    }
}

/// gizlet.io as the service asks it: what it heard, by method and path.
struct Site {
    port: u16,
    heard: Arc<Mutex<Vec<(String, String, Vec<u8>)>>>,
}

impl Site {
    fn start(jwks: String) -> Site {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let heard = Arc::new(Mutex::new(Vec::new()));
        let log = heard.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (log, jwks) = (log.clone(), jwks.clone());
                std::thread::spawn(move || Site::answer(stream, &log, &jwks));
            }
        });
        Site { port, heard }
    }

    fn answer(mut stream: TcpStream, log: &Mutex<Vec<(String, String, Vec<u8>)>>, jwks: &str) {
        let mut raw = Vec::new();
        let mut buf = [0u8; 4096];
        let split = loop {
            let Ok(n) = stream.read(&mut buf) else { return };
            if n == 0 {
                return;
            }
            raw.extend_from_slice(&buf[..n]);
            if let Some(i) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                break i;
            }
        };
        let head = String::from_utf8_lossy(&raw[..split]).into_owned();
        let mut words = head.split_whitespace();
        let (method, path) = (words.next().unwrap_or("").to_string(), words.next().unwrap_or("").to_string());
        let header = |name: &str| head.lines().filter_map(|l| l.split_once(':')).find(|(k, _)| k.trim().eq_ignore_ascii_case(name)).map(|(_, v)| v.trim().to_string());
        let length: usize = header("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
        if header("expect").is_some_and(|v| v.eq_ignore_ascii_case("100-continue")) {
            let _ = stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n");
        }
        let mut body = raw[split + 4..].to_vec();
        while body.len() < length {
            let Ok(n) = stream.read(&mut buf) else { return };
            if n == 0 {
                break;
            }
            body.extend_from_slice(&buf[..n]);
        }
        let answer = match (method.as_str(), path.as_str()) {
            ("GET", "/api/v1/lan/keys") => jwks.to_string(),
            ("GET", "/api/v1/auth/get-session") => r#"{"session":{"expiresAt":null},"user":{"id":"u-mae","name":"Mae","email":"mae@example.com"}}"#.to_string(),
            ("PUT", "/api/v1/me/device") => "{}".to_string(),
            _ => String::new(),
        };
        log.lock().unwrap().push((method, path, body));
        let status = if answer.is_empty() { "404 Not Found" } else { "200 OK" };
        let answer = if answer.is_empty() { "{}".to_string() } else { answer };
        let _ = stream.write_all(format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}", answer.len()).as_bytes());
    }

    /// The body of the first request for `path` it heard, waiting for it.
    fn heard(&self, method: &str, path: &str) -> Vec<u8> {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if let Some((_, _, body)) = self.heard.lock().unwrap().iter().find(|(m, p, _)| m == method && p == path) {
                return body.clone();
            }
            assert!(Instant::now() < deadline, "gizlet.io never heard {method} {path}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// Signed in, as a Launcher from before Wi-Fi Access leaves it (no account
/// id yet), with Wi-Fi Access and Browser Access on.
fn sign_in(prefix: &Path) {
    let store = prefix.join("device/store");
    std::fs::create_dir_all(&store).unwrap();
    std::fs::write(store.join("session"), "authorization: Bearer test-session\n").unwrap();
    std::fs::write(store.join("account.json"), r#"{"origin":"https://gizlet.io","name":"Mae","email":"mae@example.com"}"#).unwrap();
    std::fs::create_dir_all(prefix.join("device/settings")).unwrap();
    std::fs::write(prefix.join("device/settings/remote.json"), r#"{"enabled":true,"browsers":true}"#).unwrap();
}

fn set_cookie(reply: &Reply, name: &str) -> Option<String> {
    reply.headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case("set-cookie")).find_map(|(_, v)| v.strip_prefix(&format!("{name}=")).map(|v| v.split(';').next().unwrap_or("").to_string()))
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn sha(data: &[u8]) -> Vec<u8> {
    Sha256::digest(data).to_vec()
}

/// The SHA-256 of `data`, in lowercase hex.
fn sha256_hex(data: &[u8]) -> String {
    sha(data).iter().map(|b| format!("{b:02x}")).collect()
}

/// A stored zip with Unix modes, as the launcher's own tests write packages.
fn zip(files: &[(&str, &[u8], u32)]) -> Vec<u8> {
    let (mut out, mut cd) = (Vec::new(), Vec::new());
    for (name, data, mode) in files {
        let offset = out.len() as u32;
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(data);
        cd.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        cd.extend_from_slice(&0x0314u16.to_le_bytes());
        cd.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        cd.extend_from_slice(&0u32.to_le_bytes());
        cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(name.len() as u16).to_le_bytes());
        cd.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0]);
        cd.extend_from_slice(&(mode << 16).to_le_bytes());
        cd.extend_from_slice(&offset.to_le_bytes());
        cd.extend_from_slice(name.as_bytes());
    }
    let cd_offset = out.len() as u32;
    out.extend_from_slice(&cd);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&[0, 0, 0, 0]);
    out.extend_from_slice(&(files.len() as u16).to_le_bytes());
    out.extend_from_slice(&(files.len() as u16).to_le_bytes());
    out.extend_from_slice(&(cd.len() as u32).to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

fn package(id: &str, name: &str, version: &str) -> Vec<u8> {
    let manifest = serde_json::json!({
        "schema": 1, "id": id, "name": name, "version": version, "runtime": 1,
        "target": gizlet_packages::apps::device_target(), "tier": "lite", "entry": "bin/hello",
    }).to_string();
    let exe: &[u8] = b"#!/bin/sh\necho hello\n";
    let mut files: Vec<(&str, &[u8], u32)> = vec![("manifest.json", manifest.as_bytes(), 0o100644), ("bin/hello", exe, 0o100755)];
    let sums: String = files.iter().map(|(n, d, _)| format!("{}  {n}\n", sha256_hex(d))).collect();
    files.push(("CHECKSUMS", sums.as_bytes(), 0o100644));
    zip(&files)
}

fn split_package(id: &str, name: &str, version: &str, asset_payload: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let asset_meta = serde_json::json!({
        "schema": 1, "id": id, "name": "common", "mount": "assets",
    })
    .to_string();
    let mut asset_files: Vec<(&str, &[u8], u32)> = vec![
        ("asset.json", asset_meta.as_bytes(), 0o100644),
        ("data.bin", asset_payload, 0o100644),
    ];
    let asset_sums: String = asset_files.iter().map(|(n, d, _)| format!("{}  {n}\n", sha256_hex(d))).collect();
    asset_files.push(("CHECKSUMS", asset_sums.as_bytes(), 0o100644));
    let gzla = zip(&asset_files);

    let manifest = serde_json::json!({
        "schema": 4, "kind": "app", "id": id, "name": name, "version": version, "runtime": 1,
        "target": gizlet_packages::apps::device_target(), "tier": "lite", "entry": "bin/hello",
        "assets": [{ "name": "common", "mount": "assets", "size": gzla.len(), "sha256": sha256_hex(&gzla) }],
    })
    .to_string();
    let exe: &[u8] = b"#!/bin/sh\necho hello\n";
    let mut files: Vec<(&str, &[u8], u32)> = vec![
        ("manifest.json", manifest.as_bytes(), 0o100644),
        ("bin/hello", exe, 0o100755),
    ];
    let sums: String = files.iter().map(|(n, d, _)| format!("{}  {n}\n", sha256_hex(d))).collect();
    files.push(("CHECKSUMS", sums.as_bytes(), 0o100644));
    (zip(&files), gzla)
}

fn enc(path: &Path) -> String {
    path.to_str().unwrap().bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

#[test]
fn a_browser_manages_files_and_programs_and_the_service_cleans_up() {
    let dir = TestDir(std::env::temp_dir().join(format!("gizlet-remote-e2e-{}", std::process::id())));
    let prefix = dir.0.join("data");
    let home = dir.0.join("home");
    std::fs::create_dir_all(home.join("Music")).unwrap();
    std::fs::write(home.join("Music/old.mp3"), b"0123456789").unwrap();
    std::os::unix::fs::symlink("Music", home.join("tunes")).unwrap();
    std::fs::create_dir_all(&prefix).unwrap();
    std::fs::write(prefix.join("session.log"), "Gizlet launcher v0.5.1 starting\r\n\u{1b}[31moops\u{1b}[0m\r\n").unwrap();
    let signer = Signer::new("test-key");
    let site = Site::start(signer.jwks());
    sign_in(&prefix);
    let service = Service::start(&prefix, site.port);
    let (port, tls_port) = (service.port, service.tls_port);
    let home = home.canonicalize().unwrap();
    let at = |p: &str| home.join(p);
    let origin = format!("http://127.0.0.1:{port}");

    // It asked gizlet.io whom it is signed in as, told it how computers reach it, and read the ticket keys.
    site.heard("GET", "/api/v1/auth/get-session");
    let account_id = || serde_json::from_slice::<serde_json::Value>(&std::fs::read(prefix.join("device/store/account.json")).unwrap()).unwrap()["user_id"].clone();
    wait_for("the account's id is kept", || account_id() == "u-mae");
    let key = gizlet_account::wifi_access::Identity::load(&prefix).unwrap().key();
    let told: serde_json::Value = serde_json::from_slice(&site.heard("PUT", "/api/v1/me/device")).unwrap();
    if gizlet_account::wifi_access::valid_host(&gizlet_account::wifi_access::lan_host()) {
        assert_eq!((told["lan"]["key"].as_str(), told["lan"]["access"].as_bool()), (Some(key.as_str()), Some(true)), "{told}");
        assert_eq!(told["lan"]["host"].as_str(), Some(gizlet_account::wifi_access::lan_host().as_str()));
        assert!(told["lan"]["addresses"].as_array().unwrap().len() <= 8);
    } else {
        assert!(told["lan"].is_null(), "a name gizlet.io would refuse is not reported: {told}");
    }
    site.heard("GET", "/api/v1/lan/keys");
    wait_for("the site's ticket keys are kept", || prefix.join("device/store/lan-keys.json").exists());

    // Without a session: the page that signs in, and nothing else.
    let gate = request(port, "GET", "/", &[("Accept-Language", "en-US,en;q=0.9")], b"", None).unwrap();
    assert_eq!(gate.status, 200);
    let text = String::from_utf8_lossy(&gate.body).into_owned();
    assert!(text.contains("Sign In with Gizlet") && text.contains("action=\"/lan/v1/login\"") && !text.contains("Mae"), "{text}");
    assert_eq!(gate.header("referrer-policy"), Some("same-origin"), "no-referrer makes browsers send Origin: null on form POST");
    assert!(text.contains(r#"<meta name="referrer" content="same-origin">"#) && !text.contains("no-referrer"), "{text}");
    let csp = gate.header("content-security-policy").unwrap();
    assert!(csp.contains("default-src 'self'") && csp.contains(&format!("form-action 'self' http://127.0.0.1:{}", site.port)), "{csp}");
    assert!(String::from_utf8_lossy(&request(port, "GET", "/", &[("Accept-Language", "zh-CN,zh;q=0.9")], b"", None).unwrap().body).contains("用 Gizlet 账号登录"));
    for path in ["/api/info", "/api/list?path=%2F", "/api/apps", "/api/logs?unit=session&download=1", "/lan/v1/me"] {
        let reply = request(port, "GET", path, &[], b"", None).unwrap();
        assert_eq!((reply.status, reply.json()["code"].as_str()), (401, Some("unauthorized")), "{path}");
    }
    assert_eq!(request(port, "POST", "/api/mkdir", &[], br#"{"path":"/tmp/evil"}"#, None).unwrap().status, 401);
    assert_eq!(request(port, "GET", "/lan.js", &[], b"", None).unwrap().status, 200);
    let callback = request(port, "GET", "/lan/callback", &[], b"", None).unwrap();
    assert_eq!((callback.status, callback.header("referrer-policy")), (200, Some("same-origin")));
    let callback_text = String::from_utf8_lossy(&callback.body);
    assert!(callback_text.contains(r#"<meta name="referrer" content="same-origin">"#) && !callback_text.contains("no-referrer"), "{callback_text}");
    let login_get = request(port, "GET", "/lan/v1/login", &[], b"", None).unwrap();
    assert_eq!((login_get.status, login_get.header("location"), set_cookie(&login_get, "gizlet_lan_pending")), (303, Some("/"), None), "GET /lan/v1/login goes back to the sign-in page");

    // A browser: the handheld sends it to gizlet.io with a nonce and a cookie that holds it.
    let login = |headers: &[(&str, &str)]| {
        let reply = request(port, "POST", "/lan/v1/login", headers, b"", None).unwrap();
        assert_eq!(reply.status, 303);
        let to = reply.header("location").unwrap().to_string();
        let nonce = set_cookie(&reply, "gizlet_lan_pending").unwrap();
        (to, nonce)
    };
    let (to, nonce) = login(&[("Origin", &origin)]);
    assert_eq!(to, format!("http://127.0.0.1:{}/device/lan?k={key}&n={nonce}&r=http%3A%2F%2F127.0.0.1%3A{port}", site.port));
    assert_eq!(request(port, "POST", "/lan/v1/login", &[("Origin", "http://evil.example")], b"", None).unwrap().status, 403, "another page cannot start one");
    assert_eq!(request(port, "POST", "/lan/v1/login", &[("Origin", "null")], b"", None).unwrap().status, 403, "an opaque origin cannot start one");
    let ticket = |aud: &str, sub: &str, nonce: &str, kind: &str| serde_json::json!({ "ticket": signer.ticket(sub, aud, nonce, kind, if kind == "browser" { "" } else { "Mae's MacBook" }) }).to_string();
    let session = |body: &str, cookie: Option<&str>| {
        let mut headers = vec![("Origin", origin.as_str()), ("User-Agent", "Mozilla/5.0 (Macintosh) AppleWebKit/605.1.15 Version/18.0 Safari/605.1.15")];
        let cookie = cookie.map(|c| format!("gizlet_lan_pending={c}"));
        headers.push(("Cookie", cookie.as_deref().unwrap_or("")));
        request(port, "POST", "/lan/v1/session", &headers, body.as_bytes(), None).unwrap()
    };
    let code = |reply: Reply| (reply.status, reply.json()["code"].as_str().map(String::from));
    // Without the cookie that holds the nonce, a ticket is refused, and the nonce is spent.
    let first = ticket(&key, "u-mae", &nonce, "browser");
    assert_eq!(code(session(&first, None)), (401, Some("client".into())));
    assert_eq!(code(session(&first, Some(&nonce))), (401, Some("nonce".into())), "a nonce is good once");
    // Tickets for another handheld, another account, a computer over HTTP, or signed by no key it trusts.
    let (_, nonce) = login(&[]);
    assert_eq!(code(session(&ticket(&"0".repeat(64), "u-mae", &nonce, "browser"), Some(&nonce))), (401, Some("audience".into())));
    assert_eq!(code(session(&ticket(&key, "u-other", &nonce, "browser"), Some(&nonce))), (401, Some("account".into())));
    assert_eq!(code(session(&ticket(&key, "u-mae", &nonce, "desktop"), Some(&nonce))), (401, Some("client".into())));
    let stranger = Signer::new("test-key");
    let (_, nonce) = login(&[]);
    let forged = serde_json::json!({ "ticket": stranger.ticket("u-mae", &key, &nonce, "browser", "") }).to_string();
    assert_eq!(code(session(&forged, Some(&nonce))), (401, Some("ticket".into())));
    assert_eq!(code(session(r#"{"ticket":"not.a.ticket"}"#, Some(&nonce))), (401, Some("ticket".into())));
    // The right one: a session cookie, HttpOnly and SameSite=Strict, and the console in place of the sign-in page.
    let signed = session(&ticket(&key, "u-mae", &nonce, "browser"), Some(&nonce));
    assert_eq!(signed.status, 200, "{}", String::from_utf8_lossy(&signed.body));
    let set = signed.headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case("set-cookie")).map(|(_, v)| v.as_str()).find(|v| v.starts_with("gizlet_lan=")).unwrap();
    assert!(set.contains("HttpOnly") && set.contains("SameSite=Strict") && set.contains("Max-Age=43200"), "{set}");
    let browser = format!("gizlet_lan={}", set_cookie(&signed, "gizlet_lan").unwrap());
    *COOKIE.lock().unwrap() = Some(browser.clone());
    let me = request(port, "GET", "/lan/v1/me", &[], b"", None).unwrap().json();
    assert_eq!((me["account"].as_str(), me["client"]["kind"].as_str(), me["client"]["name"].as_str()), (Some("Mae"), Some("browser"), Some("Safari")));
    assert!(me["expires_in"].as_u64().unwrap() > 43_000);
    let console = request(port, "GET", "/", &[], b"", None).unwrap();
    let console_text = String::from_utf8_lossy(&console.body);
    assert_eq!(console.header("referrer-policy"), Some("same-origin"));
    assert!(console_text.contains("id=\"app\"") && console_text.contains(r#"<meta name="referrer" content="same-origin">"#) && !console_text.contains("no-referrer"), "the console");
    let notice: serde_json::Value = serde_json::from_slice(&std::fs::read(prefix.join("run/remote-notice.json")).unwrap()).unwrap();
    assert_eq!((notice["event"].as_str(), notice["name"].as_str()), (Some("connected"), Some("Safari · 127.0.0.1")));

    // A computer, over HTTPS with the key it reported: a bearer token, good there only.
    let nonce = https(tls_port, &key, "GET", "/lan/v1/challenge", &[], b"").unwrap().json()["nonce"].as_str().unwrap().to_string();
    let signed = https(tls_port, &key, "POST", "/lan/v1/session", &[], ticket(&key, "u-mae", &nonce, "desktop").as_bytes()).unwrap();
    assert_eq!(signed.status, 200, "{}", String::from_utf8_lossy(&signed.body));
    assert_eq!(signed.json()["expires_in"].as_u64(), Some(43_200));
    let token = signed.json()["token"].as_str().unwrap().to_string();
    let bearer = format!("Bearer {token}");
    let info = https(tls_port, &key, "GET", "/api/info", &[("Authorization", &bearer)], b"").unwrap();
    assert_eq!(info.status, 200);
    assert_eq!(request(port, "GET", "/api/info", &[("Authorization", &bearer), ("Cookie", "")], b"", None).unwrap().status, 401, "not over HTTP");
    assert_eq!(https(tls_port, &key, "GET", "/api/info", &[("Cookie", &browser)], b"").unwrap().status, 401, "a browser's cookie is no computer's token");
    let nonce = https(tls_port, &key, "GET", "/lan/v1/challenge", &[], b"").unwrap().json()["nonce"].as_str().unwrap().to_string();
    let browser_over_tls = https(tls_port, &key, "POST", "/lan/v1/session", &[], ticket(&key, "u-mae", &nonce, "browser").as_bytes()).unwrap();
    assert_eq!(browser_over_tls.status, 401);
    assert!(https(tls_port, &"0".repeat(64), "GET", "/lan/v1/challenge", &[], b"").is_err(), "a computer accepts only the key gizlet.io knows");
    let to_http = https(tls_port, &key, "GET", "/", &[], b"").unwrap();
    assert_eq!((to_http.status, to_http.header("location")), (307, Some(format!("http://127.0.0.1:{port}/").as_str())), "browsers sign in over HTTP, where it listens");
    assert_eq!(https(tls_port, &key, "GET", "/lan/v1/login", &[], b"").unwrap().status, 404, "browser sign-in route is HTTP-only");

    // The Launcher lists both and disconnects one; the other stays.
    let clients = || -> Vec<serde_json::Value> {
        std::fs::read(prefix.join("run/remote-clients.json")).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok()).and_then(|v| v["clients"].as_array().cloned()).unwrap_or_default()
    };
    wait_for("both clients are listed", || clients().len() == 2);
    let mac = clients().into_iter().find(|c| c["kind"] == "desktop").unwrap();
    assert_eq!((mac["name"].as_str(), mac["address"].as_str()), (Some("Mae's MacBook"), Some("127.0.0.1")));
    assert!(!clients().iter().any(|c| c.to_string().contains(&token)), "the list never holds a token");
    let id = mac["id"].as_str().unwrap().to_string();
    let out = Command::new(env!("CARGO_BIN_EXE_gizlet-cli")).args(["remote", "disconnect", &id]).env("GIZLET_PREFIX", &prefix).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    wait_for("the computer is disconnected", || https(tls_port, &key, "GET", "/api/info", &[("Authorization", &bearer)], b"").unwrap().status == 401);
    wait_for("the list follows", || clients().len() == 1);
    assert_eq!(request(port, "GET", "/api/info", &[], b"", None).unwrap().status, 200, "the browser stays");
    let status = Command::new(env!("CARGO_BIN_EXE_gizlet-cli")).arg("remote").env("GIZLET_PREFIX", &prefix).output().unwrap();
    let status = String::from_utf8_lossy(&status.stdout).into_owned();
    assert!(status.contains("wi-fi access: on") && status.contains("account: Mae") && status.contains(&format!("key: {key}")) && status.contains("browser"), "{status}");

    // What streams to a session stops once it ends: a second browser follows the log, then signs out.
    let (_, nonce) = login(&[]);
    let second = session(&ticket(&key, "u-mae", &nonce, "browser"), Some(&nonce));
    let second = format!("gizlet_lan={}", set_cookie(&second, "gizlet_lan").unwrap());
    let follower = {
        let second = second.clone();
        std::thread::spawn(move || request(port, "GET", "/api/logs?unit=session&follow=1", &[("Cookie", &second)], b"", None).unwrap())
    };
    std::thread::sleep(Duration::from_millis(800));
    assert!(!follower.is_finished(), "the log is followed");
    assert_eq!(request(port, "DELETE", "/lan/v1/session", &[("Cookie", &second)], b"", None).unwrap().status, 204);
    wait_for("the followed log stops with its session", || follower.is_finished());
    let followed = follower.join().unwrap();
    assert_eq!(followed.status, 200);
    assert!(String::from_utf8_lossy(&followed.body).contains("oops"), "{}", String::from_utf8_lossy(&followed.body));
    assert_eq!(request(port, "GET", "/api/info", &[("Cookie", &second)], b"", None).unwrap().status, 401);
    assert_eq!(request(port, "GET", "/api/info", &[], b"", None).unwrap().status, 200, "the first browser stays");

    // The page and what the handheld is.
    let page = request(port, "GET", "/", &[], b"", None).unwrap();
    assert_eq!(page.status, 200);
    assert!(page.header("content-security-policy").unwrap().contains("default-src 'self'"));
    let info = request(port, "GET", "/api/info", &[], b"", None).unwrap().json();
    let places: Vec<&str> = info["places"].as_array().unwrap().iter().map(|p| p["id"].as_str().unwrap()).collect();
    assert_eq!(places, ["home", "screenshots", "profile", "device", "root"]);
    assert_eq!(info["uploads"].as_str().unwrap(), prefix.join("device/remote-uploads").to_str().unwrap());
    assert!(info["system"]["storage"][0]["total"].as_u64().unwrap() > 0);

    // A site that points its own name at the handheld is refused, whatever it asks; its own names are not.
    let rebound = [("Host", "evil.example"), ("Origin", "http://evil.example")];
    assert_eq!(request(port, "GET", "/api/info", &rebound, b"", None).unwrap().status, 421);
    assert_eq!(request(port, "POST", "/api/mkdir", &rebound, br#"{"path":"/tmp/evil"}"#, None).unwrap().status, 421);
    assert_eq!(request(port, "GET", "/", &[("Host", &format!("localhost:{port}"))], b"", None).unwrap().status, 200);

    // Absolute paths, links shown with where they point, and a path that is not absolute.
    let list = request(port, "GET", &format!("/api/list?path={}", enc(&home)), &[], b"", None).unwrap().json();
    let tunes = list["entries"].as_array().unwrap().iter().find(|e| e["name"] == "tunes").unwrap().clone();
    assert_eq!((tunes["dir"].as_bool(), tunes["link"].as_str()), (Some(true), Some("Music")));
    assert!(list["free"].as_u64().is_some() && list["readonly"] == false);
    let through = request(port, "GET", &format!("/api/list?path={}", enc(&at("tunes"))), &[], b"", None).unwrap().json();
    assert_eq!(through["entries"][0]["name"], "old.mp3");
    let relative = request(port, "GET", "/api/list?path=Music", &[], b"", None).unwrap();
    assert_eq!((relative.status, relative.json()["code"].as_str()), (400, Some("invalid")));

    // An upload of 8 MiB and a bit, in two chunks; the second is cut off once and sent again.
    let size = (8 << 20) + 12345;
    let data: Vec<u8> = (0..size).map(|i| (i * 7 % 251) as u8).collect();
    let target = at("Music/new/big.bin");
    let start = request(port, "POST", "/api/uploads", &[], format!(r#"{{"path":{},"size":{size}}}"#, serde_json::json!(target)).as_bytes(), None).unwrap();
    assert_eq!(start.status, 201, "{}", String::from_utf8_lossy(&start.body));
    let id = start.json()["id"].as_str().unwrap().to_string();
    let part = at(&format!("Music/new/.big.bin.{id}.gizlet-part"));
    assert!(part.is_file());
    let first = 8 << 20;
    let range1 = format!("bytes 0-{}/{size}", first - 1);
    let put = |range: &str, body: &[u8], cut| request(port, "PUT", &format!("/api/uploads/{id}"), &[("Content-Range", range)], body, cut);
    assert_eq!(put(&range1, &data[..first], None).unwrap().json()["offset"].as_u64(), Some(first as u64));
    let again = put(&range1, &data[..first], None).unwrap();
    assert_eq!((again.status, again.json()["offset"].as_u64()), (409, Some(first as u64)), "a chunk sent twice");
    let range2 = format!("bytes {first}-{}/{size}", size - 1);
    put(&range2, &data[first..], Some(5000));
    std::thread::sleep(Duration::from_millis(200));
    let offset = request(port, "GET", &format!("/api/uploads/{id}"), &[], b"", None).unwrap().json();
    assert_eq!(offset["offset"].as_u64(), Some(first as u64), "a cut chunk keeps nothing");
    assert!(!target.exists());
    let done = put(&range2, &data[first..], None).unwrap().json();
    assert_eq!(done["done"], true);
    assert_eq!(sha(&std::fs::read(&target).unwrap()), sha(&data));
    assert!(!part.exists());
    // A page whose reply to the last chunk was lost asks again, and learns it is done.
    let asked = request(port, "GET", &format!("/api/uploads/{id}"), &[], b"", None).unwrap().json();
    assert_eq!((asked["offset"].as_u64(), asked["done"].as_bool()), (Some(size as u64), Some(true)));
    let exists = request(port, "POST", "/api/uploads", &[], format!(r#"{{"path":{},"size":3}}"#, serde_json::json!(at("Music/old.mp3"))).as_bytes(), None).unwrap();
    assert_eq!((exists.status, exists.json()["code"].as_str()), (409, Some("exists")));

    // A range, the folder as a zip through its link.
    let part = request(port, "GET", &format!("/api/file?path={}", enc(&at("Music/old.mp3"))), &[("Range", "bytes=2-4")], b"", None).unwrap();
    assert_eq!((part.status, part.body.as_slice()), (206, &b"234"[..]));
    assert_eq!(part.header("content-range"), Some("bytes 2-4/10"));
    let zip = request(port, "GET", &format!("/api/zip?p={}&name=Music", enc(&at("tunes"))), &[], b"", None).unwrap();
    assert_eq!(zip.status, 200);
    assert!(zip.header("content-disposition").unwrap().contains("Music.zip"));
    let zip_path = dir.0.join("Music.zip");
    std::fs::write(&zip_path, &zip.body).unwrap();
    if let Ok(test) = Command::new("unzip").arg("-t").arg(&zip_path).output() {
        assert!(test.status.success(), "{}", String::from_utf8_lossy(&test.stdout));
        let listed = String::from_utf8_lossy(&Command::new("unzip").arg("-l").arg(&zip_path).output().unwrap().stdout).into_owned();
        assert!(listed.contains("tunes/new/big.bin") && listed.contains("tunes/old.mp3"), "{listed}");
    }

    // Folders, names, deleting; another page cannot, a tool naming no page can.
    let mkdir = |path: &Path, origin: Option<&str>| {
        let headers: Vec<(&str, &str)> = origin.map(|o| vec![("Origin", o)]).unwrap_or_default();
        request(port, "POST", "/api/mkdir", &headers, format!(r#"{{"path":{}}}"#, serde_json::json!(path)).as_bytes(), None).unwrap().status
    };
    assert_eq!(mkdir(&at("Videos"), Some("http://evil.example")), 403);
    assert_eq!(mkdir(&at("Videos"), Some(&format!("http://127.0.0.1:{port}"))), 201);
    assert_eq!(mkdir(&at("Videos"), None), 409);
    let renamed = request(port, "POST", "/api/rename", &[], format!(r#"{{"path":{},"name":"晨跑.mp3"}}"#, serde_json::json!(at("Music/old.mp3"))).as_bytes(), None).unwrap();
    assert_eq!(renamed.status, 200);
    assert!(at("Music/晨跑.mp3").is_file());
    let deleted = request(port, "POST", "/api/delete", &[], serde_json::json!({ "paths": [at("Music/new"), at("Videos"), at("tunes")] }).to_string().as_bytes(), None).unwrap();
    assert_eq!(deleted.json()["deleted"], 3);
    assert!(!at("Music/new").exists() && !at("Videos").exists());
    assert!(at("Music/晨跑.mp3").exists(), "deleting a link leaves what it points to");
    let root = request(port, "POST", "/api/delete", &[], br#"{"paths":["/"]}"#, None).unwrap();
    assert_eq!(root.status, 403);

    // A package uploaded to be installed: installed, the upload gone, the Launcher told.
    let uploads = prefix.join("device/remote-uploads");
    let pkg = package("dev.example.remote", "Remote Test", "1.0.0");
    // In a folder of its own, as the page puts each package it installs.
    let path = uploads.join("a1b2c3").join("remote-test.gzl");
    let started = request(port, "POST", "/api/uploads", &[], format!(r#"{{"path":{},"size":{},"replace":true}}"#, serde_json::json!(path), pkg.len()).as_bytes(), None).unwrap().json();
    let up = started["id"].as_str().unwrap();
    let range = format!("bytes 0-{}/{}", pkg.len() - 1, pkg.len());
    assert_eq!(request(port, "PUT", &format!("/api/uploads/{up}"), &[("Content-Range", &range)], &pkg, None).unwrap().json()["done"], true);
    let installed = request(port, "POST", "/api/install", &[], format!(r#"{{"path":{}}}"#, serde_json::json!(path)).as_bytes(), None).unwrap();
    assert_eq!(installed.status, 200, "{}", String::from_utf8_lossy(&installed.body));
    assert_eq!((installed.json()["id"].as_str(), installed.json()["updated"].as_bool()), (Some("dev.example.remote"), Some(false)));
    assert!(!path.exists() && !uploads.join("a1b2c3").exists(), "the uploaded package goes once installed, with its folder");
    assert!(prefix.join("device/packages/apps/dev.example.remote/manifest.json").is_file());
    let notice: serde_json::Value = serde_json::from_slice(&std::fs::read(prefix.join("run/remote-notice.json")).unwrap()).unwrap();
    assert_eq!((notice["event"].as_str(), notice["name"].as_str()), (Some("installed"), Some("Remote Test")));

    // A Schema 4 split package uploaded into its own job folder cleans up both .gzl and companion .gzla plus the job folder.
    let (split_gzl, split_gzla) = split_package("dev.example.splitremote", "Split Remote", "1.0.0", b"remote-asset-v1");
    let split_dir = uploads.join("splitjob1");
    let split_gzl_path = split_dir.join("split-remote.gzl");
    let split_gzla_path = split_dir.join("dev.example.splitremote-assets-common.gzla");
    for (p, data) in [(&split_gzla_path, &split_gzla), (&split_gzl_path, &split_gzl)] {
        let started = request(port, "POST", "/api/uploads", &[], format!(r#"{{"path":{},"size":{},"replace":true}}"#, serde_json::json!(p), data.len()).as_bytes(), None).unwrap().json();
        let up = started["id"].as_str().unwrap();
        let range = format!("bytes 0-{}/{}", data.len() - 1, data.len());
        assert_eq!(request(port, "PUT", &format!("/api/uploads/{up}"), &[("Content-Range", &range)], data, None).unwrap().json()["done"], true);
    }
    let split_installed = request(port, "POST", "/api/install", &[], format!(r#"{{"path":{}}}"#, serde_json::json!(split_gzl_path)).as_bytes(), None).unwrap();
    assert_eq!(split_installed.status, 200, "{}", String::from_utf8_lossy(&split_installed.body));
    assert!(!split_gzl_path.exists() && !split_gzla_path.exists() && !split_dir.exists(), "uploaded split .gzl, companion .gzla, and job folder are cleaned up");
    assert_eq!(std::fs::read(prefix.join("device/packages/apps/dev.example.splitremote/assets/data.bin")).unwrap(), b"remote-asset-v1");

    // Installing a split package from an ordinary user folder keeps both .gzl and companion .gzla intact.
    let home_split_gzl = home.join("split-remote.gzl");
    let home_split_gzla = home.join("dev.example.splitremote-assets-common.gzla");
    let (split_gzl_v2, split_gzla_v2) = split_package("dev.example.splitremote", "Split Remote", "1.1.0", b"remote-asset-v2");
    std::fs::write(&home_split_gzl, &split_gzl_v2).unwrap();
    std::fs::write(&home_split_gzla, &split_gzla_v2).unwrap();
    let home_split_resp = request(port, "POST", "/api/install", &[], format!(r#"{{"path":{}}}"#, serde_json::json!(home_split_gzl)).as_bytes(), None).unwrap();
    assert_eq!(home_split_resp.status, 200, "{}", String::from_utf8_lossy(&home_split_resp.body));
    assert!(home_split_gzl.exists() && home_split_gzla.exists(), "user-folder split package and companion stay intact");
    assert_eq!(std::fs::read(prefix.join("device/packages/apps/dev.example.splitremote/assets/data.bin")).unwrap(), b"remote-asset-v2");
    let _ = request(port, "POST", "/api/apps/dev.example.splitremote/uninstall", &[], b"", None).unwrap();
    // The same package again is an update; a file that is not a package is refused with why.
    std::fs::write(home.join("again.gzl"), package("dev.example.remote", "Remote Test", "1.1.0")).unwrap();
    let again = request(port, "POST", "/api/install", &[], format!(r#"{{"path":{}}}"#, serde_json::json!(home.join("again.gzl"))).as_bytes(), None).unwrap().json();
    assert_eq!((again["version"].as_str(), again["updated"].as_bool(), again["origin_recorded"].as_bool()), (Some("1.1.0"), Some(true), Some(false)));
    assert!(home.join("again.gzl").exists(), "a package elsewhere stays");
    // With the Store release a computer downloaded it as, the handheld records where it came from.
    let origins = || -> serde_json::Value { serde_json::from_slice(&std::fs::read(prefix.join("device/store/origins.json")).unwrap()).unwrap() };
    let install_from = |name: &str, version: &str, origin: serde_json::Value| {
        let pkg = package("dev.example.remote", "Remote Test", version);
        std::fs::write(home.join(name), &pkg).unwrap();
        let mut origin = origin;
        origin["version"] = version.into();
        origin["sha256"] = sha256_hex(&pkg).into();
        let body = serde_json::json!({ "path": home.join(name), "origin": origin });
        request(port, "POST", "/api/install", &[], body.to_string().as_bytes(), None).unwrap()
    };
    let theirs = install_from("theirs.gzl", "1.2.0", serde_json::json!({ "repo": "github.com/them/remote", "repository_id": 7, "tag": "v1.2.0", "channel": "dev" }));
    assert_eq!(theirs.status, 200, "{}", String::from_utf8_lossy(&theirs.body));
    assert_eq!((theirs.json()["updated"].as_bool(), theirs.json()["origin_recorded"].as_bool()), (Some(true), Some(true)));
    let record = &origins()["dev.example.remote"];
    assert_eq!((record["repo"].as_str(), record["repository_id"].as_u64(), record["version"].as_str(), record["channel"].as_str()), (Some("github.com/them/remote"), Some(7), Some("1.2.0"), Some("dev")));
    // Another repository's release with the same ID replaces it, and its record replaces theirs.
    let mine = install_from("mine.gzl", "1.3.0", serde_json::json!({ "repo": "gizlet.io/me/remote", "repository_id": 1_000_000_000_001u64 }));
    assert_eq!((mine.status, mine.json()["origin_recorded"].as_bool()), (200, Some(true)));
    let record = &origins()["dev.example.remote"];
    assert_eq!((record["repo"].as_str(), record["repository_id"].as_u64(), record["tag"].as_str(), record["channel"].as_str()), (Some("gizlet.io/me/remote"), Some(1_000_000_000_001), Some("v1.3.0"), Some("stable")));
    // An origin that does not describe the package installs nothing.
    let pkg = package("dev.example.remote", "Remote Test", "1.4.0");
    std::fs::write(home.join("wrong.gzl"), &pkg).unwrap();
    let body = serde_json::json!({ "path": home.join("wrong.gzl"), "origin": { "repo": "github.com/them/remote", "version": "1.3.9", "sha256": sha256_hex(&pkg) } });
    let wrong = request(port, "POST", "/api/install", &[], body.to_string().as_bytes(), None).unwrap();
    assert_eq!(wrong.status, 422, "{}", String::from_utf8_lossy(&wrong.body));
    assert_eq!(origins()["dev.example.remote"]["repo"].as_str(), Some("gizlet.io/me/remote"));
    // A file without one replaces it too, and takes the record away.
    let file = request(port, "POST", "/api/install", &[], format!(r#"{{"path":{}}}"#, serde_json::json!(home.join("again.gzl"))).as_bytes(), None).unwrap().json();
    assert_eq!((file["version"].as_str(), file["origin_recorded"].as_bool()), (Some("1.1.0"), Some(false)));
    assert!(origins().get("dev.example.remote").is_none());
    std::fs::write(home.join("broken.gzl"), b"PK not really").unwrap();
    let broken = request(port, "POST", "/api/install", &[], format!(r#"{{"path":{}}}"#, serde_json::json!(home.join("broken.gzl"))).as_bytes(), None).unwrap();
    assert_eq!((broken.status, broken.json()["code"].as_str()), (422, Some("failed")));
    assert!(!broken.json()["message"].as_str().unwrap().is_empty());
    let programs = request(port, "GET", "/api/apps", &[], b"", None).unwrap().json();
    let mine = programs["programs"].as_array().unwrap().iter().find(|p| p["id"] == "dev.example.remote").unwrap().clone();
    assert_eq!((mine["name"].as_str(), mine["version"].as_str(), mine["kind"].as_str()), (Some("Remote Test"), Some("1.1.0"), Some("app")));
    // Opening it on the screen needs Gizlet OS; uninstalling keeps nothing of it but the profile's data.
    let opened = request(port, "POST", "/api/apps/dev.example.remote/start", &[], b"", None).unwrap();
    assert_eq!(opened.status, 422);
    let removed = request(port, "POST", "/api/apps/dev.example.remote/uninstall", &[], b"", None).unwrap();
    assert_eq!((removed.status, removed.json()["removed"].as_str()), (200, Some("Remote Test")));
    assert!(!prefix.join("device/packages/apps/dev.example.remote").exists());
    let gone = request(port, "POST", "/api/apps/dev.example.remote/uninstall", &[], b"", None).unwrap();
    assert_eq!(gone.status, 422);
    assert_eq!(request(port, "POST", "/api/services/dev.example.none/fly", &[], b"", None).unwrap().status, 422);
    // Updating the system and restarting need Gizlet OS.
    let runtime = request(port, "POST", "/api/system/runtime", &[], format!(r#"{{"path":{}}}"#, serde_json::json!(home.join("again.gzl"))).as_bytes(), None).unwrap();
    assert_eq!((runtime.status, runtime.json()["message"].as_str()), (422, Some("this works on Gizlet OS")));
    assert_eq!(request(port, "POST", "/api/system/reboot", &[], b"", None).unwrap().status, 422);
    assert_eq!(request(port, "GET", "/api/logs?unit=--since%3Dtoday", &[], b"", None).unwrap().status, 400);
    // The Launcher's console, which goes to a file rather than the journal, without its terminal escapes.
    let console = request(port, "GET", "/api/logs?unit=session&download=1", &[], b"", None).unwrap();
    assert_eq!((console.status, String::from_utf8_lossy(&console.body).as_ref()), (200, "Gizlet launcher v0.5.1 starting\noops\n"));

    // Full hardware, boot, and sleep diagnostics: JSON view, text download, and snapshot save.
    let diag = request(port, "GET", "/api/diagnostics", &[], b"", None).unwrap();
    assert_eq!(diag.status, 200);
    let diag_json = diag.json();
    assert!(diag_json["text"].as_str().unwrap_or("").contains("# GIZLET HARDWARE & SLEEP DIAGNOSTICS v1"));
    assert!(diag_json["summary"]["sleep"].as_str().is_some());
    let diag_dl = request(port, "GET", "/api/diagnostics?format=text&download=1", &[], b"", None).unwrap();
    assert_eq!(diag_dl.status, 200);
    assert!(diag_dl.header("content-disposition").unwrap_or("").contains("attachment"));
    assert!(String::from_utf8_lossy(&diag_dl.body).contains("== Sleep & Wakeup"));
    let diag_save = request(port, "POST", "/api/diagnostics/save", &[], b"", None).unwrap();
    assert_eq!(diag_save.status, 200);
    assert!(prefix.join("device/diagnostics/hw-report-latest.txt").is_file());
    let cli_diag = Command::new(env!("CARGO_BIN_EXE_gizlet-cli"))
        .args(["diag", "--json"])
        .env("GIZLET_PREFIX", &prefix)
        .output()
        .unwrap();
    assert!(cli_diag.status.success(), "{}", String::from_utf8_lossy(&cli_diag.stderr));
    let cli_diag_json: serde_json::Value = serde_json::from_slice(&cli_diag.stdout).unwrap();
    assert_eq!(cli_diag_json["meta"]["schema"].as_u64(), Some(1));

    // An upload left unfinished goes when the service stops, and so does its status.
    let started = request(port, "POST", "/api/uploads", &[], format!(r#"{{"path":{},"size":100}}"#, serde_json::json!(at("half.bin"))).as_bytes(), None).unwrap();
    assert_eq!(started.status, 201);
    let half = at(&format!(".half.bin.{}.gizlet-part", started.json()["id"].as_str().unwrap()));
    assert!(half.exists());
    // Browser Access off: the browser's session ends, the page says where to turn it on, and browsers cannot sign in.
    let out = Command::new(env!("CARGO_BIN_EXE_gizlet-cli")).args(["remote", "browsers", "off"]).env("GIZLET_PREFIX", &prefix).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    wait_for("the browser's session ends", || request(port, "GET", "/api/info", &[], b"", None).unwrap().status == 401);
    let off = request(port, "GET", "/", &[("Accept-Language", "en")], b"", None).unwrap();
    let off = String::from_utf8_lossy(&off.body).into_owned();
    assert!(off.contains("Browser Access is off") && !off.contains("/lan/v1/login"), "{off}");
    let refused = request(port, "POST", "/lan/v1/login", &[], b"", None).unwrap();
    assert_eq!((refused.status, refused.json()["code"].as_str()), (403, Some("browsers_off")));
    let login_get_off = request(port, "GET", "/lan/v1/login", &[], b"", None).unwrap();
    assert_eq!((login_get_off.status, login_get_off.header("location")), (303, Some("/")));
    let nonce = https(tls_port, &key, "GET", "/lan/v1/challenge", &[], b"").unwrap().json()["nonce"].as_str().unwrap().to_string();
    let computer = https(tls_port, &key, "POST", "/lan/v1/session", &[], ticket(&key, "u-mae", &nonce, "desktop").as_bytes()).unwrap();
    assert_eq!(computer.status, 200, "computers go on as before");
    *COOKIE.lock().unwrap() = None;

    let mut service = service;
    unsafe { libc::kill(service.child.id() as libc::pid_t, libc::SIGTERM) };
    let deadline = Instant::now() + Duration::from_secs(5);
    while service.child.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "the service did not exit");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(!half.exists());
    assert!(!prefix.join("run/remote.json").exists());
    assert!(TcpStream::connect(("127.0.0.1", port)).is_err(), "the address no longer answers");
}

#[test]
fn signed_out_nothing_listens_and_signing_out_stops_the_service() {
    let dir = TestDir(std::env::temp_dir().join(format!("gizlet-remote-signout-{}", std::process::id())));
    let prefix = dir.0.join("data");
    std::fs::create_dir_all(&prefix).unwrap();
    let site = Site::start(Signer::new("k").jwks());

    // Signed out, the service serves nothing and says so.
    let out = Service::command(&prefix, site.port).output().unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("not signed in"), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(!prefix.join("run/remote.json").exists());
    let on = Command::new(env!("CARGO_BIN_EXE_gizlet-cli")).args(["remote", "on"]).env("GIZLET_PREFIX", &prefix).output().unwrap();
    assert!(!on.status.success() && String::from_utf8_lossy(&on.stderr).contains("sign in first"));

    // Signed in it serves; signed out, it stops by itself and forgets its key.
    sign_in(&prefix);
    let mut service = Service::start(&prefix, site.port);
    let (port, tls_port) = (service.port, service.tls_port);
    assert_eq!(request(port, "GET", "/api/info", &[], b"", None).unwrap().status, 401);
    let logout = Command::new(env!("CARGO_BIN_EXE_gizlet-cli"))
        .args(["store", "logout"])
        .env("GIZLET_PREFIX", &prefix)
        .env("GIZLET_MIRROR", format!("http://127.0.0.1:{}", site.port))
        .output()
        .unwrap();
    assert!(logout.status.success(), "{}", String::from_utf8_lossy(&logout.stderr));
    assert!(gizlet_account::wifi_access::Identity::load(&prefix).is_none(), "the key goes with the session");
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = service.child.try_wait().unwrap() {
            break status;
        }
        assert!(Instant::now() < deadline, "the service did not stop");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(status.success(), "a sign-out is no failure, so systemd does not start it again");
    assert!(!prefix.join("run/remote.json").exists());
    assert!(TcpStream::connect(("127.0.0.1", port)).is_err() && TcpStream::connect(("127.0.0.1", tls_port)).is_err(), "nothing listens");
}
