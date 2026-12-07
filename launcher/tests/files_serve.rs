//! Wi-Fi Transfer's service end to end, as the Launcher runs it on a
//! computer: `gizlet files serve` reads its hello, answers on loopback, and
//! tells the Launcher what happens in JSON lines. Pairing with the key and the
//! code, the Host and Origin checks, an upload that loses its connection and
//! goes on, ranges, a folder as a zip, renaming, deleting, an install the
//! Launcher answers, the code changing after five wrong tries, and the
//! unfinished upload deleted when the Launcher closes the service's input.
#![cfg(all(unix, not(feature = "gizlet-os")))]

use sha2::{Digest, Sha256};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

struct TestDir(PathBuf);

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Service {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<serde_json::Value>,
    port: u16,
    ready: serde_json::Value,
}

impl Service {
    fn start(home: &std::path::Path) -> Service {
        let mut child = Command::new(env!("CARGO_BIN_EXE_gizlet-cli"))
            .args(["files", "serve"])
            .env("GIZLET_FILES_PORT", "0")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let hello = serde_json::json!({ "hello": { "device": "gizlet-test", "profile": "小明", "home": home } });
        writeln!(stdin, "{hello}").unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                let _ = tx.send(serde_json::from_str(&line).unwrap());
            }
        });
        let mut service = Service { child, stdin: Some(stdin), lines, port: 0, ready: serde_json::Value::Null };
        let ready = service.wait_for("ready");
        let local = ready["local"].as_str().unwrap();
        service.port = local.rsplit_once(':').unwrap().1.parse().unwrap();
        service.ready = ready;
        service
    }

    /// The next line of `kind`, skipping the others.
    fn wait_for(&mut self, kind: &str) -> serde_json::Value {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let line = self.lines.recv_timeout(left).unwrap_or_else(|_| panic!("no {kind} from the service"));
            if let Some(value) = line.get(kind) {
                return value.clone();
            }
        }
    }

    fn send(&mut self, line: serde_json::Value) {
        let stdin = self.stdin.as_mut().unwrap();
        writeln!(stdin, "{line}").unwrap();
        stdin.flush().unwrap();
    }

    fn host(&self) -> String {
        format!("127.0.0.1:{}", self.port)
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

/// One request on its own connection; `cut` sends only that much of the body and hangs up.
fn request(port: u16, method: &str, path: &str, headers: &[(&str, &str)], body: &[u8], cut: Option<usize>) -> Option<Reply> {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    let mut head = format!("{method} {path} HTTP/1.1\r\nConnection: close\r\nContent-Length: {}\r\n", body.len());
    let has_host = headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("host"));
    if !has_host {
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
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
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

fn sha(data: &[u8]) -> Vec<u8> {
    Sha256::digest(data).to_vec()
}

#[test]
fn a_browser_pairs_uploads_downloads_and_the_service_cleans_up() {
    let dir = TestDir(std::env::temp_dir().join(format!("gizlet-files-e2e-{}", std::process::id())));
    let home = dir.0.join("home");
    std::fs::create_dir_all(home.join("Music")).unwrap();
    std::fs::write(home.join("Music/old.mp3"), b"0123456789").unwrap();
    std::fs::write(home.join("game.gzl"), b"PK not really").unwrap();
    let mut service = Service::start(&home);
    let port = service.port;
    // A pairing request whose body never comes is answered and closed, not kept.
    let stalled = std::thread::spawn(move || {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
        let head = format!("POST /api/pair HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\nContent-Length: 100\r\n\r\n");
        stream.write_all(head.as_bytes()).unwrap();
        let started = Instant::now();
        let mut answer = Vec::new();
        let _ = stream.read_to_end(&mut answer);
        (started.elapsed(), String::from_utf8_lossy(&answer).into_owned())
    });
    let host = service.host();
    let origin = format!("http://{host}");
    let code = service.ready["code"].as_str().unwrap().to_string();
    let key = service.ready["key"].as_str().unwrap().to_string();
    assert_eq!(code.len(), 6);

    // Another name, as DNS rebinding would send, is refused; so is a request without a session.
    assert_eq!(request(port, "GET", "/api/places", &[("Host", "evil.example:8080")], b"", None).unwrap().status, 421);
    let page = request(port, "GET", "/", &[], b"", None).unwrap();
    assert_eq!(page.status, 200);
    assert!(page.header("content-security-policy").unwrap().contains("default-src 'self'"));
    let unpaired = request(port, "GET", "/api/places", &[], b"", None).unwrap();
    assert_eq!((unpaired.status, unpaired.json()["code"].as_str()), (401, Some("pair")));

    // Pairing: from another page it is refused, a wrong code counts, the key works.
    let other = request(port, "POST", "/api/pair", &[("Origin", "http://evil.example")], br#"{"code":"000000"}"#, None).unwrap();
    assert_eq!(other.status, 403);
    let wrong_code = if code == "000000" { "111111" } else { "000000" };
    let wrong = request(port, "POST", "/api/pair", &[("Origin", &origin)], format!(r#"{{"code":"{wrong_code}"}}"#).as_bytes(), None).unwrap();
    assert_eq!((wrong.status, wrong.json()["tries_left"].as_u64()), (401, Some(4)));
    let ua = "Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Mobile/15E148 Safari/604.1";
    let paired = request(port, "POST", "/api/pair", &[("Origin", &origin), ("User-Agent", ua)], format!(r#"{{"key":"{key}"}}"#).as_bytes(), None).unwrap();
    assert_eq!(paired.status, 204);
    let cookie = paired.header("set-cookie").unwrap().split(';').next().unwrap().to_string();
    assert!(paired.header("set-cookie").unwrap().contains("HttpOnly; SameSite=Strict"));
    let clients = service.wait_for("clients");
    assert_eq!(clients[0]["agent"], "iPhone · Safari");
    let auth = [("Cookie", cookie.as_str()), ("Origin", origin.as_str())];

    let places = request(port, "GET", "/api/places", &auth, b"", None).unwrap().json();
    assert_eq!((places["device"].as_str(), places["profile"].as_str()), (Some("gizlet-test"), Some("小明")));
    assert_eq!(places["places"][0]["id"], "home");

    // An upload of 8 MiB and a bit, in two chunks; the second is cut off once and sent again.
    let size = (8 << 20) + 12345;
    let data: Vec<u8> = (0..size).map(|i| (i * 7 % 251) as u8).collect();
    let start = request(port, "POST", "/api/uploads", &auth, format!(r#"{{"place":"home","path":"Music/new/big.bin","size":{size},"replace":false,"queued":{{"files":2,"bytes":99}}}}"#).as_bytes(), None).unwrap();
    assert_eq!(start.status, 201, "{}", String::from_utf8_lossy(&start.body));
    let id = start.json()["id"].as_str().unwrap().to_string();
    let part = home.join(format!("Music/new/.big.bin.{id}.gizlet-part"));
    assert!(part.is_file());
    let first = 8 << 20;
    let range1 = format!("bytes 0-{}/{size}", first - 1);
    let put = |range: &str, body: &[u8], cut| request(port, "PUT", &format!("/api/uploads/{id}"), &[auth[0], auth[1], ("Content-Range", range)], body, cut);
    assert_eq!(put(&range1, &data[..first], None).unwrap().json()["offset"].as_u64(), Some(first as u64));
    let again = put(&range1, &data[..first], None).unwrap();
    assert_eq!((again.status, again.json()["offset"].as_u64()), (409, Some(first as u64)), "a chunk sent twice");
    let range2 = format!("bytes {first}-{}/{size}", size - 1);
    put(&range2, &data[first..], Some(5000));
    std::thread::sleep(Duration::from_millis(200));
    let offset = request(port, "GET", &format!("/api/uploads/{id}"), &auth, b"", None).unwrap().json();
    assert_eq!(offset["offset"].as_u64(), Some(first as u64), "a cut chunk keeps nothing");
    assert!(!home.join("Music/new/big.bin").exists());
    let done = put(&range2, &data[first..], None).unwrap().json();
    assert_eq!(done["done"], true);
    assert_eq!(sha(&std::fs::read(home.join("Music/new/big.bin")).unwrap()), sha(&data));
    assert!(!part.exists());
    // A page whose reply to the last chunk was lost asks again, and learns it is done.
    let asked = request(port, "GET", &format!("/api/uploads/{id}"), &auth, b"", None).unwrap().json();
    assert_eq!((asked["offset"].as_u64(), asked["done"].as_bool()), (Some(size as u64), Some(true)));
    let received = service.wait_for("received");
    assert_eq!((received["path"].as_str(), received["size"].as_u64()), (Some("Music/new/big.bin"), Some(size as u64)));

    // Same name again, a name with a symbolic link on the way, and a path out of the place.
    let exists = request(port, "POST", "/api/uploads", &auth, br#"{"place":"home","path":"Music/old.mp3","size":3}"#, None).unwrap();
    assert_eq!((exists.status, exists.json()["code"].as_str()), (409, Some("exists")));
    std::os::unix::fs::symlink("/", home.join("root")).unwrap();
    let through = request(port, "GET", "/api/list?place=home&path=root%2Fetc", &auth, b"", None).unwrap();
    assert_eq!((through.status, through.json()["code"].as_str()), (403, Some("forbidden")));
    let out = request(port, "GET", "/api/file?place=home&path=..%2F..%2Fetc%2Fpasswd", &auth, b"", None).unwrap();
    assert_eq!(out.status, 403);

    // Listing, a range, the folder as a zip.
    let list = request(port, "GET", "/api/list?place=home&path=Music", &auth, b"", None).unwrap().json();
    let mut names: Vec<&str> = list["entries"].as_array().unwrap().iter().map(|e| e["name"].as_str().unwrap()).collect();
    names.sort();
    assert_eq!(names, ["new", "old.mp3"]);
    let part = request(port, "GET", "/api/file?place=home&path=Music%2Fold.mp3", &[auth[0], ("Range", "bytes=2-4")], b"", None).unwrap();
    assert_eq!((part.status, part.body.as_slice()), (206, &b"234"[..]));
    assert_eq!(part.header("content-range"), Some("bytes 2-4/10"));
    let zip = request(port, "GET", "/api/zip?place=home&p=Music&name=Music", &auth, b"", None).unwrap();
    assert_eq!(zip.status, 200);
    assert!(zip.header("content-disposition").unwrap().contains("Music.zip"));
    let zip_path = dir.0.join("Music.zip");
    std::fs::write(&zip_path, &zip.body).unwrap();
    if let Ok(test) = Command::new("unzip").arg("-t").arg(&zip_path).output() {
        assert!(test.status.success(), "{}", String::from_utf8_lossy(&test.stdout));
        let listed = String::from_utf8_lossy(&Command::new("unzip").arg("-l").arg(&zip_path).output().unwrap().stdout).into_owned();
        assert!(listed.contains("Music/new/big.bin") && listed.contains("Music/old.mp3"), "{listed}");
    }

    // Folders, names, deleting.
    assert_eq!(request(port, "POST", "/api/mkdir", &auth, br#"{"place":"home","path":"Videos"}"#, None).unwrap().status, 201);
    assert_eq!(request(port, "POST", "/api/mkdir", &auth, br#"{"place":"home","path":"Videos"}"#, None).unwrap().status, 409);
    let renamed = request(port, "POST", "/api/rename", &auth, r#"{"place":"home","path":"Music/old.mp3","name":"晨跑.mp3"}"#.as_bytes(), None).unwrap();
    assert_eq!(renamed.status, 200);
    assert!(home.join("Music/晨跑.mp3").is_file());
    let deleted = request(port, "POST", "/api/delete", &auth, br#"{"place":"home","paths":["Music/new","Videos"]}"#, None).unwrap();
    assert_eq!(deleted.json()["deleted"], 2);
    assert!(!home.join("Music/new").exists() && !home.join("Videos").exists());
    let root = request(port, "POST", "/api/delete", &auth, br#"{"place":"home","paths":[""]}"#, None).unwrap();
    assert_eq!(root.status, 403);
    assert!(home.is_dir());

    // An install: the Launcher hears it and answers.
    let asked = request(port, "POST", "/api/install", &auth, br#"{"place":"home","path":"game.gzl"}"#, None).unwrap();
    assert_eq!(asked.status, 202);
    let install_id = asked.json()["id"].as_str().unwrap().to_string();
    let heard = service.wait_for("install");
    assert_eq!((heard["id"].as_str(), heard["path"].as_str()), (Some(install_id.as_str()), Some("game.gzl")));
    service.send(serde_json::json!({ "install": { "id": install_id, "state": "rejected", "message": "not a package" } }));
    std::thread::sleep(Duration::from_millis(200));
    let state = request(port, "GET", &format!("/api/install/{install_id}"), &auth, b"", None).unwrap().json();
    assert_eq!((state["state"].as_str(), state["message"].as_str()), (Some("rejected"), Some("not a package")));

    // Five wrong codes in a row: the code and key change, and the Launcher hears them.
    let mut last = None;
    for _ in 0..5 {
        last = request(port, "POST", "/api/pair", &[("Origin", &origin)], format!(r#"{{"code":"{wrong_code}"}}"#).as_bytes(), None);
    }
    assert_eq!(last.unwrap().json()["code"], "pair_reset");
    let fresh = service.wait_for("ready");
    assert_ne!(fresh["key"], serde_json::Value::String(key.clone()));
    // Even the new code is refused for a while, so guessing stays slow.
    let new_code = fresh["code"].as_str().unwrap();
    let locked = request(port, "POST", "/api/pair", &[("Origin", &origin)], format!(r#"{{"code":"{new_code}"}}"#).as_bytes(), None).unwrap();
    assert_eq!((locked.status, locked.json()["code"].as_str()), (429, Some("pair_wait")));
    assert!((1..=30).contains(&locked.json()["retry_after"].as_u64().unwrap()));
    let stale = request(port, "POST", "/api/pair", &[("Origin", &origin)], format!(r#"{{"key":"{key}"}}"#).as_bytes(), None).unwrap();
    assert_eq!(stale.status, 401, "the old QR code no longer pairs");
    // The session paired before still works until X on the handheld.
    assert_eq!(request(port, "GET", "/api/places", &auth, b"", None).unwrap().status, 200);
    service.send(serde_json::json!({ "reset": true }));
    let after = service.wait_for("ready");
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(request(port, "GET", "/api/places", &auth, b"", None).unwrap().status, 401, "X signs every browser out");

    let (waited, answer) = stalled.join().unwrap();
    assert!(answer.starts_with("HTTP/1.1 400") && waited < Duration::from_secs(20), "{waited:?} {answer}");

    // An upload left unfinished goes when the Launcher closes the service's input.
    let paired = request(port, "POST", "/api/pair", &[("Origin", &origin)], format!(r#"{{"key":"{}"}}"#, fresh["key"].as_str().unwrap()).as_bytes(), None);
    assert_eq!(paired.as_ref().unwrap().status, 401, "the key changed again with X");
    let code = after["code"].as_str().unwrap();
    let paired = request(port, "POST", "/api/pair", &[("Origin", &origin)], format!(r#"{{"code":"{code}"}}"#).as_bytes(), None).unwrap();
    let cookie = paired.header("set-cookie").unwrap().split(';').next().unwrap().to_string();
    let auth = [("Cookie", cookie.as_str()), ("Origin", origin.as_str())];
    let started = request(port, "POST", "/api/uploads", &auth, br#"{"place":"home","path":"half.bin","size":100}"#, None).unwrap();
    assert_eq!(started.status, 201);
    let half = home.join(format!(".half.bin.{}.gizlet-part", started.json()["id"].as_str().unwrap()));
    assert!(half.exists());
    drop(service.stdin.take());
    let deadline = Instant::now() + Duration::from_secs(5);
    while service.child.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "the service did not exit");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(!half.exists());
    assert!(TcpStream::connect(("127.0.0.1", port)).is_err(), "the address no longer answers");
}
