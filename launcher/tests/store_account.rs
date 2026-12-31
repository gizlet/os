//! `gizlet store login`, downloads and `gizlet store logout` against a stand-in
//! for gizlet.io: the device flow, the device's id, and where its session goes.
//! A `curl` first on PATH sends what is asked of https://gizlet.io, the
//! official site, and of https://elsewhere.test to the test's server over
//! plain HTTP; nothing else can be reached.
#![cfg(all(unix, not(feature = "gizlet-os")))]

use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

struct TestDir(PathBuf);

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Clone, Debug)]
struct Seen {
    method: String,
    path: String,
    headers: BTreeMap<String, String>,
    body: String,
}

const PACKAGE: &[u8] = b"not really a package";

/// Answers as gizlet.io would; approves the sign-in on the second time it is asked.
/// An `old` site does not know `PUT /api/v1/me/device` yet.
fn answer(seen: &[Seen], request: &Seen, port: u16, forgotten: &AtomicBool, old: &AtomicBool) -> (u16, Vec<u8>) {
    let json = |status: u16, value: serde_json::Value| (status, value.to_string().into_bytes());
    let sha: String = Sha256::digest(PACKAGE).iter().map(|b| format!("{b:02x}")).collect();
    let path = request.path.split('?').next().unwrap();
    match (request.method.as_str(), path) {
        ("POST", "/api/v1/auth/device/code") => json(200, serde_json::json!({
            "device_code": "device-secret", "user_code": "ABCD2345",
            "verification_uri": "https://gizlet.io/device", "interval": 1, "expires_in": 60,
        })),
        ("POST", "/api/v1/auth/device/token") => {
            if seen.iter().filter(|s| s.path == "/api/v1/auth/device/token").count() < 2 {
                json(400, serde_json::json!({ "error": "authorization_pending", "error_description": "waiting" }))
            } else {
                let session = if forgotten.load(Ordering::SeqCst) { "session-2" } else { "session-1" };
                json(200, serde_json::json!({ "access_token": session, "token_type": "Bearer", "expires_in": 86400 }))
            }
        }
        ("GET", "/api/v1/auth/get-session") => match request.headers.get("authorization").map(String::as_str) {
            Some("Bearer session-1") if !forgotten.load(Ordering::SeqCst) => {
                json(200, serde_json::json!({ "session": { "expiresAt": "2099-01-02T03:04:05.000Z" }, "user": { "name": "Mae", "email": "mae@example.com" } }))
            }
            Some("Bearer session-2") => json(200, serde_json::json!({ "session": { "expiresAt": "2099-01-02T03:04:05.000Z" }, "user": { "name": "Mae", "email": "mae@example.com" } })),
            _ => (200, b"null".to_vec()),
        },
        ("POST", "/api/v1/auth/sign-out") => json(200, serde_json::json!({ "success": true })),
        ("PUT", "/api/v1/me/device") if !old.load(Ordering::SeqCst) => {
            let said: serde_json::Value = serde_json::from_str(&request.body).unwrap();
            json(200, serde_json::json!({ "id": "s1", "client_id": "gizlet-os", "name": said["name"], "model": said["model"], "os_version": said["os_version"] }))
        }
        ("GET", "/api/v1/resolve") => {
            let repo = request.path.split("url=").nth(1).unwrap().replace("%2F", "/");
            json(200, serde_json::json!({ "repo": repo }))
        }
        ("GET", p) if p.ends_with("/install") => {
            let repo = p.trim_start_matches("/api/v1/gizlets/").trim_end_matches("/install");
            let name = repo.rsplit('/').next().unwrap();
            // b's package is on the official site, c's on another, and d's on the official site, which sends it on.
            let site = if name == "c" { "https://elsewhere.test" } else { "https://gizlet.io" };
            json(200, serde_json::json!({
                "repo": repo, "repository_id": 7, "id": format!("dev.example.{name}"), "name": name, "kind": "app",
                "category": "game", "version": "1.0.0", "tag": "v1.0.0",
                "package": { "file": "x.gzl", "target": gizlet_packages::apps::device_target(), "tier": "lite",
                    "size": PACKAGE.len(), "sha256": sha, "url": format!("{site}/assets/{repo}/v1.0.0/x.gzl") },
            }))
        }
        ("GET", p) if p.starts_with("/assets/github.com/fixture/d/") => (302, format!("http://127.0.0.1:{port}/elsewhere{p}").into_bytes()),
        ("GET", p) if p.starts_with("/assets/") || p.starts_with("/elsewhere/assets/") => (200, PACKAGE.to_vec()),
        // Community API endpoints (likes, ratings, comments/replies)
        ("GET", "/api/v1/me/likes") => {
            if request.headers.get("authorization").map(String::as_str) != Some("Bearer session-1")
                || forgotten.load(Ordering::SeqCst)
            {
                json(401, serde_json::json!({ "error": { "code": "unauthorized", "message": "Sign in required" } }))
            } else {
                json(200, serde_json::json!({ "likes": ["github.com/fixture/b"] }))
            }
        }
        ("PUT", p) if p.starts_with("/api/v1/me/likes/") => {
            if request.headers.get("authorization").map(String::as_str) != Some("Bearer session-1")
                || forgotten.load(Ordering::SeqCst)
            {
                json(401, serde_json::json!({ "error": { "code": "unauthorized", "message": "Expired" } }))
            } else {
                let repo = p.trim_start_matches("/api/v1/me/likes/");
                json(200, serde_json::json!({ "repo": repo, "liked": true, "likes": 12 }))
            }
        }
        ("DELETE", p) if p.starts_with("/api/v1/me/likes/") => {
            if request.headers.get("authorization").map(String::as_str) != Some("Bearer session-1")
                || forgotten.load(Ordering::SeqCst)
            {
                json(401, serde_json::json!({ "error": { "code": "unauthorized", "message": "Expired" } }))
            } else {
                let repo = p.trim_start_matches("/api/v1/me/likes/");
                json(200, serde_json::json!({ "repo": repo, "liked": false, "likes": 11 }))
            }
        }
        ("GET", p) if p.starts_with("/api/v1/me/ratings/") => {
            if request.headers.get("authorization").map(String::as_str) != Some("Bearer session-1")
                || forgotten.load(Ordering::SeqCst)
            {
                json(401, serde_json::json!({ "error": { "code": "unauthorized", "message": "Expired" } }))
            } else {
                let repo = p.trim_start_matches("/api/v1/me/ratings/");
                json(200, serde_json::json!({ "repo": repo, "stars": null, "rating": { "average": 4.2, "count": 5 } }))
            }
        }
        ("PUT", p) if p.starts_with("/api/v1/me/ratings/") => {
            if request.headers.get("authorization").map(String::as_str) != Some("Bearer session-1")
                || forgotten.load(Ordering::SeqCst)
            {
                json(401, serde_json::json!({ "error": { "code": "unauthorized", "message": "Expired" } }))
            } else {
                let repo = p.trim_start_matches("/api/v1/me/ratings/");
                if repo == "github.com/fixture/mine" {
                    json(403, serde_json::json!({ "error": { "code": "own_gizlet", "message": "Cannot rate own gizlet" } }))
                } else {
                    let body: serde_json::Value = serde_json::from_str(&request.body).unwrap_or_default();
                    let stars = body["stars"].as_u64().unwrap_or(5);
                    json(200, serde_json::json!({
                        "repo": repo, "stars": stars, "rating": { "average": 4.5, "count": 6 }
                    }))
                }
            }
        }
        ("DELETE", p) if p.starts_with("/api/v1/me/ratings/") => {
            if request.headers.get("authorization").map(String::as_str) != Some("Bearer session-1")
                || forgotten.load(Ordering::SeqCst)
            {
                json(401, serde_json::json!({ "error": { "code": "unauthorized", "message": "Expired" } }))
            } else {
                (204, Vec::new())
            }
        }
        ("GET", p) if p.starts_with("/api/v1/gizlets/") && p.ends_with("/comments") => {
            let repo = p.trim_start_matches("/api/v1/gizlets/").trim_end_matches("/comments");
            json(200, serde_json::json!({
                "repo": repo,
                "count": 2,
                "comments": [{
                    "id": 101,
                    "parent_id": null,
                    "author": { "name": "Alice", "developer": true },
                    "body": "Welcome!",
                    "deleted": false,
                    "created_at": "2026-12-30T10:00:00Z",
                    "replies": [{
                        "id": 102,
                        "parent_id": 101,
                        "author": { "name": "Mae", "developer": false },
                        "body": "Love it",
                        "deleted": false,
                        "created_at": "2026-12-30T10:05:00Z",
                        "replies": []
                    }]
                }],
                "next_cursor": null
            }))
        }
        ("GET", p) if p.starts_with("/api/v1/me/comments/") => {
            if request.headers.get("authorization").map(String::as_str) != Some("Bearer session-1")
                || forgotten.load(Ordering::SeqCst)
            {
                json(401, serde_json::json!({ "error": { "code": "unauthorized", "message": "Expired" } }))
            } else {
                let repo = p.trim_start_matches("/api/v1/me/comments/");
                json(200, serde_json::json!({ "repo": repo, "comments": [102] }))
            }
        }
        ("POST", p) if p.starts_with("/api/v1/me/comments/") => {
            if request.headers.get("authorization").map(String::as_str) != Some("Bearer session-1")
                || forgotten.load(Ordering::SeqCst)
            {
                json(401, serde_json::json!({ "error": { "code": "unauthorized", "message": "Expired" } }))
            } else {
                let body: serde_json::Value = serde_json::from_str(&request.body).unwrap_or_default();
                let text = body["body"].as_str().unwrap_or("");
                let parent_id = body["parent_id"].as_u64();
                if text == "spam" {
                    json(429, serde_json::json!({ "error": { "code": "rate_limited", "message": "Too fast" } }))
                } else if parent_id == Some(999) {
                    json(404, serde_json::json!({ "error": { "code": "no_parent", "message": "Parent gone" } }))
                } else if parent_id == Some(888) {
                    json(409, serde_json::json!({ "error": { "code": "thread_full", "message": "Thread full" } }))
                } else {
                    json(201, serde_json::json!({
                        "id": if parent_id.is_some() { 202 } else { 201 },
                        "parent_id": parent_id,
                        "author": { "name": "Mae", "developer": false },
                        "body": text,
                        "deleted": false,
                        "created_at": "2026-12-30T11:00:00Z",
                        "replies": []
                    }))
                }
            }
        }
        ("DELETE", p) if p.starts_with("/api/v1/me/comments/") => {
            if request.headers.get("authorization").map(String::as_str) != Some("Bearer session-1")
                || forgotten.load(Ordering::SeqCst)
            {
                json(401, serde_json::json!({ "error": { "code": "unauthorized", "message": "Expired" } }))
            } else {
                (204, Vec::new())
            }
        }
        _ => json(404, serde_json::json!({ "error": { "code": "not_found", "message": "Not found" } })),
    }
}

fn serve(listener: TcpListener, seen: Arc<Mutex<Vec<Seen>>>, forgotten: Arc<AtomicBool>, old: Arc<AtomicBool>) {
    let port = listener.local_addr().unwrap().port();
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let _ = handle(stream, &seen, port, &forgotten, &old);
    }
}

fn handle(mut stream: TcpStream, seen: &Mutex<Vec<Seen>>, port: u16, forgotten: &AtomicBool, old: &AtomicBool) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut parts = line.split_whitespace();
    let (method, path) = (parts.next().unwrap_or_default().to_string(), parts.next().unwrap_or_default().to_string());
    let mut headers = BTreeMap::new();
    loop {
        let mut header = String::new();
        reader.read_line(&mut header)?;
        let header = header.trim_end();
        if header.is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }
    let length: usize = headers.get("content-length").and_then(|l| l.parse().ok()).unwrap_or(0);
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    let request = Seen { method, path, headers, body: String::from_utf8_lossy(&body).into_owned() };
    let (status, reply) = {
        let mut seen = seen.lock().unwrap();
        seen.push(request.clone());
        answer(&seen, &request, port, forgotten, old)
    };
    if status == 302 {
        let location = String::from_utf8(reply).unwrap();
        write!(stream, "HTTP/1.1 302 Found\r\nlocation: {location}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")?;
        return Ok(());
    }
    write!(stream, "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", reply.len())?;
    stream.write_all(&reply)
}

/// A `curl` that sends the two sites to the server at `port` and refuses every other.
fn fake_curl(bin: &Path, port: u16) {
    use std::os::unix::fs::PermissionsExt;

    let real = Command::new("sh").args(["-c", "command -v curl"]).output().unwrap();
    let real = String::from_utf8(real.stdout).unwrap();
    fs::create_dir_all(bin).unwrap();
    let script = format!(
        r#"#!/bin/sh
n=$#
for argument do
    case "$argument" in
        https://gizlet.io/*) argument="http://127.0.0.1:{port}${{argument#https://gizlet.io}}" ;;
        https://elsewhere.test/*) argument="http://127.0.0.1:{port}/elsewhere${{argument#https://elsewhere.test}}" ;;
        https://*) exit 7 ;;
        =https) argument="=http,https" ;;
    esac
    set -- "$@" "$argument"
done
shift "$n"
exec {} "$@"
"#,
        real.trim()
    );
    fs::write(bin.join("curl"), script).unwrap();
    fs::set_permissions(bin.join("curl"), fs::Permissions::from_mode(0o755)).unwrap();
}

fn cli(root: &Path, origin: &str, args: &[&str], env: &[(&str, &str)]) -> Output {
    let path = format!("{}:{}", root.join("bin").display(), std::env::var("PATH").unwrap_or_default());
    let mut command = Command::new(env!("CARGO_BIN_EXE_gizlet-cli"));
    command.args(args).env("GIZLET_PREFIX", root).env("PATH", path).env("GIZLET_MIRROR", origin);
    command.envs(env.iter().copied()).output().unwrap()
}

#[test]
fn signing_in_names_the_device_and_its_downloads() {
    let dir = TestDir(std::env::temp_dir().join(format!("gizlet-store-account-{}", std::process::id())));
    let _ = fs::remove_dir_all(&dir.0);
    fs::create_dir_all(&dir.0).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let origin = format!("http://127.0.0.1:{port}");
    fake_curl(&dir.0.join("bin"), port);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let forgotten = Arc::new(AtomicBool::new(false));
    let log = seen.clone();
    let server_forgotten = forgotten.clone();
    std::thread::spawn(move || serve(listener, log, server_forgotten, Arc::new(AtomicBool::new(false))));
    let requests = |path: &str| seen.lock().unwrap().iter().filter(|s| s.path.starts_with(path)).cloned().collect::<Vec<_>>();
    let store = dir.0.join("device/store");

    let login = cli(&dir.0, &origin, &["store", "login"], &[]);
    let out = String::from_utf8_lossy(&login.stdout);
    assert!(login.status.success(), "{login:?}");
    assert!(out.contains("open https://gizlet.io/device and enter the code ABCD2345"), "{out}");
    assert!(out.contains("signed in as Mae <mae@example.com>"), "{out}");

    let id = fs::read_to_string(store.join("device-id")).unwrap();
    assert!(gizlet_account::is_device_id(&id), "{id}");
    let code = &requests("/api/v1/auth/device/code")[0];
    assert_eq!(serde_json::from_str::<serde_json::Value>(&code.body).unwrap()["client_id"], "gizlet-os");
    let polls = requests("/api/v1/auth/device/token");
    assert_eq!(polls.len(), 2);
    for poll in &polls {
        assert_eq!(poll.headers.get("x-gizlet-device"), Some(&id));
        let grant: serde_json::Value = serde_json::from_str(&poll.body).unwrap();
        assert_eq!(grant["device_code"], "device-secret");
        assert_eq!(grant["grant_type"], "urn:ietf:params:oauth:grant-type:device_code");
    }
    let session = store.join("session");
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&session).unwrap().permissions().mode() & 0o777, 0o600);
    }
    let account: serde_json::Value = serde_json::from_slice(&fs::read(store.join("account.json")).unwrap()).unwrap();
    assert_eq!(account["origin"], origin);
    assert_eq!(account["expires_at"], 4_071_006_245u64, "when the site said the session ends");
    // Signed in, the device tells its account what it is, as Settings → System shows it.
    let mut this_device = serde_json::to_value(gizlet_account::DeviceInfo::detect()).unwrap();
    assert_eq!(this_device["name"], gizlet_base::machine::hostname().trim());
    this_device.as_object_mut().unwrap().remove("lan");
    // And how computers of the account reach it over Wi-Fi: the LAN key made at sign-in, and the switch, off on a computer.
    let key = gizlet_account::wifi_access::Identity::load(&dir.0).expect("a LAN key made at sign-in").key();
    let reportable = gizlet_account::wifi_access::valid_host(&gizlet_account::wifi_access::lan_host());
    let reports = || {
        requests("/api/v1/me/device").iter().map(|r| {
            assert_eq!(r.method, "PUT");
            let mut body = serde_json::from_str::<serde_json::Value>(&r.body).unwrap();
            let lan = body.as_object_mut().unwrap().remove("lan").expect("lan, null or not");
            assert_eq!(body, this_device);
            if reportable {
                let reported = lan["key"].as_str().unwrap_or("");
                assert!(reported.len() == 64 && reported.bytes().all(|b| b.is_ascii_hexdigit()), "{lan}");
                assert_eq!(lan["access"].as_bool(), Some(false), "{lan}");
            } else {
                assert!(lan.is_null(), "{lan}");
            }
            r.headers.get("authorization").cloned().unwrap_or_default()
        }).collect::<Vec<_>>()
    };
    assert_eq!(reports(), ["Bearer session-1"]);
    if reportable {
        let first: serde_json::Value = serde_json::from_str(&requests("/api/v1/me/device")[0].body).unwrap();
        assert_eq!(first["lan"]["key"].as_str(), Some(key.as_str()), "the key it keeps is the one it reported");
    }
    let again = cli(&dir.0, &origin, &["store", "login"], &[]);
    assert!(String::from_utf8_lossy(&again.stdout).contains(&format!("signed in to {origin} as Mae")), "{again:?}");
    assert_eq!(requests("/api/v1/auth/device/code").len(), 1);
    // Checking the session tells it again.
    assert_eq!(reports(), ["Bearer session-1"; 2]);

    // The packages are not ones, so installing fails after the download, which is what this is about.
    for repo in ["github.com/fixture/b", "github.com/fixture/c", "github.com/fixture/d"] {
        let install = cli(&dir.0, &origin, &["store", "install", repo], &[]);
        assert!(!install.status.success(), "{install:?}");
        let error = String::from_utf8_lossy(&install.stderr);
        assert!(!error.contains("cannot reach") && !error.contains("download failed"), "{repo}: {error}");
    }
    let carries = |seen: &Seen| (seen.headers.get("x-gizlet-device").cloned(), seen.headers.get("authorization").cloned());
    let both = (Some(id.clone()), Some("Bearer session-1".to_string()));
    let on_site = requests("/assets/github.com/fixture/b/");
    assert_eq!(on_site.iter().map(carries).collect::<Vec<_>>(), std::slice::from_ref(&both));
    let elsewhere = requests("/elsewhere/assets/github.com/fixture/c/");
    assert_eq!(elsewhere.iter().map(carries).collect::<Vec<_>>(), [(None, None)]);
    // Sent on by the official site: asked again without them, and fetched where it was sent.
    let sent_on = requests("/assets/github.com/fixture/d/");
    assert_eq!(sent_on.iter().map(carries).collect::<Vec<_>>(), [both, (None, None)]);
    assert_eq!(requests("/elsewhere/assets/github.com/fixture/d/").iter().map(carries).collect::<Vec<_>>(), [(None, None)]);
    // Only downloads carry the session; Store API calls stay unauthenticated while carrying anonymous X-Gizlet-Device and standardized GizletOS UA.
    let api_requests = requests("/api/v1/gizlets/");
    assert!(!api_requests.is_empty());
    assert!(api_requests.iter().all(|r| !r.headers.contains_key("authorization")));
    assert!(api_requests.iter().all(|r| r.headers.get("x-gizlet-device") == Some(&id)));
    assert!(api_requests.iter().all(|r| r.headers.get("user-agent").is_some_and(|ua| ua.starts_with("GizletOS/"))));
    assert!(on_site.iter().all(|r| r.headers.get("user-agent").is_some_and(|ua| ua.starts_with("GizletOS/"))));

    let logout = cli(&dir.0, &origin, &["store", "logout"], &[]);
    assert!(logout.status.success(), "{logout:?}");
    let out = &requests("/api/v1/auth/sign-out")[0];
    assert_eq!(out.headers.get("authorization").map(String::as_str), Some("Bearer session-1"));
    assert_eq!(out.headers.get("origin").map(String::as_str), Some(origin.as_str()));
    assert!(!session.exists() && !store.join("account.json").exists());
    assert!(fs::read_dir(&store).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().ends_with(".ending")), "the session set aside was ended and deleted");
    assert_eq!(fs::read_to_string(store.join("device-id")).unwrap(), id);
    assert_eq!(reports().len(), 2, "signed out, the device says nothing");

    let after = cli(&dir.0, &origin, &["store", "install", "github.com/fixture/b"], &[]);
    assert!(!after.status.success(), "{after:?}");
    let last = requests("/assets/github.com/fixture/b/").pop().unwrap();
    assert_eq!(last.headers.get("x-gizlet-device"), Some(&id));
    assert_eq!(last.headers.get("authorization"), None);

    // Signed in again; then the site forgets the session: the device finds out and signs in afresh.
    let login = cli(&dir.0, &origin, &["store", "login"], &[]);
    assert!(String::from_utf8_lossy(&login.stdout).contains("signed in as Mae"), "{login:?}");
    forgotten.store(true, Ordering::SeqCst);
    let again = cli(&dir.0, &origin, &["store", "login"], &[]);
    let out = String::from_utf8_lossy(&again.stdout);
    assert!(out.contains("enter the code ABCD2345") && out.contains("signed in as Mae"), "{again:?}");
    assert_eq!(requests("/api/v1/auth/device/code").len(), 3);
    assert_eq!(fs::read_to_string(&session).unwrap(), "authorization: Bearer session-2\n");
    // A session the site forgot says nothing; the new one does.
    assert_eq!(reports(), ["Bearer session-1", "Bearer session-1", "Bearer session-1", "Bearer session-2"]);
    assert!(fs::read_dir(&store).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().contains(".pending")));
}

#[test]
fn gizlet_mirror_allows_local_http_for_account_and_downloads() {
    let dir = TestDir(std::env::temp_dir().join(format!("gizlet-store-mirror-http-{}", std::process::id())));
    let _ = fs::remove_dir_all(&dir.0);
    fs::create_dir_all(&dir.0).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let forgotten = Arc::new(AtomicBool::new(false));
    let log = seen.clone();
    // A site from before devices said what they are: signing in works all the same.
    std::thread::spawn(move || serve(listener, log, forgotten, Arc::new(AtomicBool::new(true))));
    let origin = format!("http://127.0.0.1:{port}");

    let run_cli = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_gizlet-cli"))
            .args(args)
            .env("GIZLET_PREFIX", &dir.0)
            .env("GIZLET_MIRROR", &origin)
            .output()
            .unwrap()
    };

    let login = run_cli(&["store", "login"]);
    assert!(login.status.success(), "{login:?}");
    let out = String::from_utf8_lossy(&login.stdout);
    assert!(out.contains("signed in as Mae <mae@example.com>"), "{out}");
    assert!(String::from_utf8_lossy(&login.stderr).contains(&format!("telling {origin} what this device is")), "{login:?}");
    assert!(dir.0.join("device/store/session").exists());

    let install = run_cli(&["store", "install", "github.com/fixture/b"]);
    assert!(!install.status.success(), "{install:?}");
    let error = String::from_utf8_lossy(&install.stderr);
    assert!(!error.contains("cannot reach") && !error.contains("download failed"), "{error}");

    let id = fs::read_to_string(dir.0.join("device/store/device-id")).unwrap();
    let requests = seen.lock().unwrap();
    let download = requests.iter().find(|s| s.path.starts_with("/assets/github.com/fixture/b/")).unwrap();
    assert_eq!(download.headers.get("x-gizlet-device"), Some(&id));
    assert_eq!(download.headers.get("authorization").map(String::as_str), Some("Bearer session-1"));
    drop(requests);

    let logout = run_cli(&["store", "logout"]);
    assert!(logout.status.success(), "{logout:?}");
}

#[test]
fn store_community_cli_like_rate_comment_and_session_expiry() {
    let dir = TestDir(std::env::temp_dir().join(format!("gizlet-store-community-{}", std::process::id())));
    let _ = fs::remove_dir_all(&dir.0);
    fs::create_dir_all(&dir.0).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let origin = format!("http://127.0.0.1:{port}");
    fake_curl(&dir.0.join("bin"), port);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let forgotten = Arc::new(AtomicBool::new(false));
    let log = seen.clone();
    let server_forgotten = forgotten.clone();
    std::thread::spawn(move || serve(listener, log, server_forgotten, Arc::new(AtomicBool::new(false))));

    // 1. Public comments work signed out without Authorization header (plain & --json).
    let comments = cli(&dir.0, &origin, &["store", "comments", "github.com/fixture/b"], &[]);
    assert!(comments.status.success(), "{comments:?}");
    let out = String::from_utf8_lossy(&comments.stdout);
    assert!(out.contains("Alice") && out.contains("Welcome!") && out.contains("Love it"), "{out}");
    let comments_json = cli(&dir.0, &origin, &["store", "comments", "github.com/fixture/b", "--json"], &[]);
    assert!(comments_json.status.success(), "{comments_json:?}");
    let parsed: serde_json::Value = serde_json::from_slice(&comments_json.stdout).unwrap();
    assert_eq!(parsed["count"], 2);
    {
        let reqs = seen.lock().unwrap();
        let req = reqs.iter().find(|r| r.path.ends_with("/comments")).unwrap();
        assert!(!req.headers.contains_key("authorization"));
    }

    // 2. Signed-out like fails cleanly.
    let denied = cli(&dir.0, &origin, &["store", "like", "github.com/fixture/b"], &[]);
    assert!(!denied.status.success());

    // 3. Sign in and exercise like/likes/unlike/rate/unrate/comment/reply/delete-comment.
    let login = cli(&dir.0, &origin, &["store", "login"], &[]);
    assert!(login.status.success(), "{login:?}");

    let liked = cli(&dir.0, &origin, &["store", "like", "github.com/fixture/b"], &[]);
    assert!(liked.status.success(), "{liked:?}");
    assert!(String::from_utf8_lossy(&liked.stdout).contains("12"));

    let likes = cli(&dir.0, &origin, &["store", "likes"], &[]);
    assert!(likes.status.success(), "{likes:?}");
    assert!(String::from_utf8_lossy(&likes.stdout).contains("github.com/fixture/b"));

    let unliked = cli(&dir.0, &origin, &["store", "unlike", "github.com/fixture/b"], &[]);
    assert!(unliked.status.success(), "{unliked:?}");

    let rated = cli(&dir.0, &origin, &["store", "rate", "github.com/fixture/b", "5"], &[]);
    assert!(rated.status.success(), "{rated:?}");
    assert!(String::from_utf8_lossy(&rated.stdout).contains("5"));

    let own = cli(&dir.0, &origin, &["store", "rate", "github.com/fixture/mine", "5"], &[]);
    assert!(!own.status.success());
    assert!(String::from_utf8_lossy(&own.stderr).contains("Cannot rate own gizlet"));

    let unrated = cli(&dir.0, &origin, &["store", "unrate", "github.com/fixture/b"], &[]);
    assert!(unrated.status.success(), "{unrated:?}");

    let posted = cli(&dir.0, &origin, &["store", "comment", "github.com/fixture/b", "Great game!"], &[]);
    assert!(posted.status.success(), "{posted:?}");
    assert!(String::from_utf8_lossy(&posted.stdout).contains("#201"));

    let replied = cli(&dir.0, &origin, &["store", "comment", "github.com/fixture/b", "--reply", "101", "Thanks!"], &[]);
    assert!(replied.status.success(), "{replied:?}");
    assert!(String::from_utf8_lossy(&replied.stdout).contains("#202"));

    let no_parent = cli(&dir.0, &origin, &["store", "comment", "github.com/fixture/b", "--reply", "999", "Hi"], &[]);
    assert!(!no_parent.status.success());
    let thread_full = cli(&dir.0, &origin, &["store", "comment", "github.com/fixture/b", "--reply", "888", "Hi"], &[]);
    assert!(!thread_full.status.success());
    let rate_limited = cli(&dir.0, &origin, &["store", "comment", "github.com/fixture/b", "spam"], &[]);
    assert!(!rate_limited.status.success());

    let deleted = cli(&dir.0, &origin, &["store", "delete-comment", "201"], &[]);
    assert!(deleted.status.success(), "{deleted:?}");

    // 4. Server forgets session -> 401 deletes local session and account.json on disk.
    let store = dir.0.join("device/store");
    assert!(store.join("session").exists() && store.join("account.json").exists());
    forgotten.store(true, Ordering::SeqCst);
    let expired = cli(&dir.0, &origin, &["store", "like", "github.com/fixture/b"], &[]);
    assert!(!expired.status.success());
    assert!(!store.join("session").exists(), "401 must remove expired session file");
    assert!(!store.join("account.json").exists(), "401 must remove stale account.json");
}
