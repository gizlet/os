//! Remote Connection's service end to end, as a computer's Launcher runs it:
//! `gizlet remote serve` on loopback with a scratch data root. Its status
//! file, absolute paths and links, an upload that loses its connection and
//! goes on, ranges, a folder as a zip, renaming, deleting, another page
//! refused, installing and uninstalling a package with the Launcher told, a
//! service's controls, and the unfinished upload deleted on SIGTERM.
#![cfg(all(unix, not(feature = "gizlet-os")))]

use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

struct TestDir(PathBuf);

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Service {
    child: Child,
    port: u16,
}

impl Drop for Service {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Service {
    fn start(prefix: &Path) -> Service {
        let child = Command::new(env!("CARGO_BIN_EXE_gizlet-cli"))
            .args(["remote", "serve"])
            .env("GIZLET_PREFIX", prefix)
            .env("GIZLET_REMOTE_PORT", "0")
            .env("GIZLET_REMOTE_HOST", "127.0.0.1")
            .env("GIZLET_SESSION_LOG", prefix.join("session.log"))
            .spawn()
            .unwrap();
        // The service says where it listens once it does.
        let status = prefix.join("run/remote.json");
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(port) = std::fs::read(&status).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok()).and_then(|v| v["port"].as_u64()) {
                return Service { child, port: port as u16 };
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

/// One request on its own connection; `cut` sends only that much of the body and hangs up.
fn request(port: u16, method: &str, path: &str, headers: &[(&str, &str)], body: &[u8], cut: Option<usize>) -> Option<Reply> {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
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

fn hex(data: &[u8]) -> String {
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
        "target": gizlet_launcher::apps::device_target(), "tier": "lite", "entry": "bin/hello",
    }).to_string();
    let exe: &[u8] = b"#!/bin/sh\necho hello\n";
    let mut files: Vec<(&str, &[u8], u32)> = vec![("manifest.json", manifest.as_bytes(), 0o100644), ("bin/hello", exe, 0o100755)];
    let sums: String = files.iter().map(|(n, d, _)| format!("{}  {n}\n", hex(d))).collect();
    files.push(("CHECKSUMS", sums.as_bytes(), 0o100644));
    zip(&files)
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
    let service = Service::start(&prefix);
    let port = service.port;
    let home = home.canonicalize().unwrap();
    let at = |p: &str| home.join(p);

    // The page and what the handheld is.
    let page = request(port, "GET", "/", &[], b"", None).unwrap();
    assert_eq!(page.status, 200);
    assert!(page.header("content-security-policy").unwrap().contains("default-src 'self'"));
    let info = request(port, "GET", "/api/info", &[], b"", None).unwrap().json();
    let places: Vec<&str> = info["places"].as_array().unwrap().iter().map(|p| p["id"].as_str().unwrap()).collect();
    assert_eq!(places, ["home", "profile", "device", "root"]);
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
    // The same package again is an update; a file that is not a package is refused with why.
    std::fs::write(home.join("again.gzl"), package("dev.example.remote", "Remote Test", "1.1.0")).unwrap();
    let again = request(port, "POST", "/api/install", &[], format!(r#"{{"path":{}}}"#, serde_json::json!(home.join("again.gzl"))).as_bytes(), None).unwrap().json();
    assert_eq!((again["version"].as_str(), again["updated"].as_bool()), (Some("1.1.0"), Some(true)));
    assert!(home.join("again.gzl").exists(), "a package elsewhere stays");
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

    // An upload left unfinished goes when the service stops, and so does its status.
    let started = request(port, "POST", "/api/uploads", &[], format!(r#"{{"path":{},"size":100}}"#, serde_json::json!(at("half.bin"))).as_bytes(), None).unwrap();
    assert_eq!(started.status, 201);
    let half = at(&format!(".half.bin.{}.gizlet-part", started.json()["id"].as_str().unwrap()));
    assert!(half.exists());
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
