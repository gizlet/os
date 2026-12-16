//! End-to-end Store, CLI, multi-file download, `.part` resume, hard-link reuse,
//! fallback download, and same-ID cross-repo replacement tests for Split Asset Packages
//! (`.gzl` Schema 4 + `.gzla` Schema 1).
#![cfg(all(unix, not(feature = "gizlet-os")))]

use gizlet_launcher::apps::{self, Library};
use gizlet_launcher::store::{Channel, FileOrigin, Progress, Store};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};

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
    range: Option<String>,
    body: String,
}

fn sha(data: &[u8]) -> String {
    Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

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
    out.extend_from_slice(&[0, 0]);
    out
}

fn make_zip_with_checksums(files: &[(&str, &[u8], u32)]) -> Vec<u8> {
    let mut all = files.to_vec();
    let sums: String = all.iter().map(|(n, d, _)| format!("{}  {n}\n", sha(d))).collect();
    all.push(("CHECKSUMS", sums.as_bytes(), 0o100644));
    zip(&all)
}

fn make_gzla(id: &str, name: &str, mount: &str, files: &[(&str, &[u8], u32)]) -> Vec<u8> {
    let mut meta = serde_json::json!({
        "schema": 1,
        "id": id,
        "name": name,
    });
    if !mount.is_empty() {
        meta["mount"] = serde_json::json!(mount);
    }
    let meta_bytes = meta.to_string().into_bytes();
    let mut entries: Vec<(&str, &[u8], u32)> = vec![("asset.json", &meta_bytes, 0o100644)];
    entries.extend_from_slice(files);
    make_zip_with_checksums(&entries)
}

fn make_split_gzl(
    id: &str,
    version: &str,
    target: &str,
    script: &[u8],
    assets: &[(&str, &str, &[u8])],
) -> Vec<u8> {
    let manifest_assets: Vec<serde_json::Value> = assets
        .iter()
        .map(|(name, mount, bytes)| {
            serde_json::json!({
                "name": name,
                "mount": mount,
                "size": bytes.len(),
                "sha256": sha(bytes),
            })
        })
        .collect();
    let manifest = serde_json::json!({
        "schema": 4,
        "kind": "app",
        "id": id,
        "name": "Split Game",
        "category": "game",
        "version": version,
        "runtime": 1,
        "target": target,
        "tier": "lite",
        "entry": "bin/game",
        "assets": manifest_assets,
    })
    .to_string()
    .into_bytes();
    make_zip_with_checksums(&[
        ("manifest.json", &manifest, 0o100644),
        ("bin/game", script, 0o100755),
    ])
}

struct HttpResp {
    status: u16,
    body: Vec<u8>,
    /// If `Some(n)`, send `Content-Length: body.len()` (or range slice) then truncate after `n` bytes to test `.part` resume.
    truncate_after: Option<usize>,
}

impl HttpResp {
    fn ok(body: Vec<u8>) -> Self {
        Self { status: 200, body, truncate_after: None }
    }
    fn not_found() -> Self {
        Self {
            status: 404,
            body: serde_json::json!({"error":{"code":"not_found","message":"not found"}})
                .to_string()
                .into_bytes(),
            truncate_after: None,
        }
    }
}

fn serve<F>(handler: F) -> (String, Arc<Mutex<Vec<Seen>>>)
where
    F: Fn(&Seen) -> HttpResp + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let handler = Arc::new(handler);
    let seen_bg = Arc::clone(&seen);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let seen_bg = Arc::clone(&seen_bg);
            let handler = Arc::clone(&handler);
            std::thread::spawn(move || handle(stream, seen_bg, handler));
        }
    });
    (origin, seen)
}

fn handle<F>(mut stream: TcpStream, seen: Arc<Mutex<Vec<Seen>>>, handler: Arc<F>)
where
    F: Fn(&Seen) -> HttpResp,
{
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut first = String::new();
    if reader.read_line(&mut first).unwrap_or(0) == 0 {
        return;
    }
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("").to_owned();
    let path = parts.next().unwrap_or("").to_owned();
    let mut length = 0usize;
    let mut range: Option<String> = None;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                length = v.trim().parse().unwrap_or(0);
            } else if k.trim().eq_ignore_ascii_case("range") {
                range = Some(v.trim().to_owned());
            }
        }
    }
    let mut body = vec![0u8; length];
    if length > 0 {
        let _ = reader.read_exact(&mut body);
    }
    let request = Seen { method, path, range: range.clone(), body: String::from_utf8_lossy(&body).into_owned() };
    seen.lock().unwrap().push(request.clone());
    let resp = handler(&request);
    let ctype = if resp.body.starts_with(b"PK") {
        "application/octet-stream"
    } else {
        "application/json"
    };

    if resp.status == 200 {
        if let Some(start) = range
            .as_deref()
            .and_then(|r| r.strip_prefix("bytes="))
            .and_then(|r| r.strip_suffix('-'))
            .and_then(|n| n.parse::<usize>().ok())
            .filter(|&s| s < resp.body.len())
        {
            let slice = &resp.body[start..];
            let total = resp.body.len();
            let head = format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Type: {ctype}\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {start}-{}/{total}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                total - 1,
                slice.len(),
            );
            let _ = stream.write_all(head.as_bytes());
            let to_send = resp.truncate_after.map_or(slice, |n| &slice[..n.min(slice.len())]);
            let _ = stream.write_all(to_send);
            let _ = stream.flush();
            return;
        }
    }
    let reason = if resp.status == 200 { "OK" } else { "Not Found" };
    let head = format!(
        "HTTP/1.1 {} {reason}\r\nContent-Type: {ctype}\r\nAccept-Ranges: bytes\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        resp.status,
        resp.body.len(),
    );
    let _ = stream.write_all(head.as_bytes());
    let to_send = resp.truncate_after.map_or(resp.body.as_slice(), |n| &resp.body[..n.min(resp.body.len())]);
    let _ = stream.write_all(to_send);
    let _ = stream.flush();
}

fn cli(prefix: &Path, origin: &str, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_gizlet-cli"))
        .args(args)
        .env("GIZLET_PREFIX", prefix)
        .env("GIZLET_MIRROR", origin)
        .env("GIZLET_TIER", "lite")
        .output()
        .unwrap()
}

fn ok(output: Output) -> String {
    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn store_split_assets_install_resume_reuse_fallback_cross_repo_and_cli() {
    let dir = TestDir(std::env::temp_dir().join(format!(
        "gizlet-split-assets-e2e-{}",
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
    )));
    let prefix = dir.0.join("prefix");
    fs::create_dir_all(&prefix).unwrap();
    let target = apps::device_target();
    let id = "io.gizlet.sky-merchant";

    // Two shared asset packs with nested mounts ("assets" and "assets/hd") to test multi-file
    // downloads, `.part` resume, sibling preservation, and hard-link reuse.
    let big_pak = vec![0x5Au8; 64 * 1024];
    let hd_tex = vec![0xA5u8; 32 * 1024];
    let common_gzla = make_gzla(
        id,
        "common",
        "assets",
        &[
            ("game.pak", &big_pak, 0o100644),
            ("music/theme.ogg", b"ogg-data", 0o100644),
        ],
    );
    let hd_gzla = make_gzla(id, "hd", "assets/hd", &[("tex.bin", &hd_tex, 0o100644)]);

    let gzl_v1 = make_split_gzl(
        id,
        "1.0.0",
        &target,
        b"#!/bin/sh\necho v1\n",
        &[("common", "assets", &common_gzla), ("hd", "assets/hd", &hd_gzla)],
    );
    let gzl_v2 = make_split_gzl(
        id,
        "1.1.0",
        &target,
        b"#!/bin/sh\necho v2\n",
        &[("common", "assets", &common_gzla), ("hd", "assets/hd", &hd_gzla)],
    );
    let gzl_v3 = make_split_gzl(
        id,
        "1.2.0",
        &target,
        b"#!/bin/sh\necho v3\n",
        &[("common", "assets", &common_gzla), ("hd", "assets/hd", &hd_gzla)],
    );

    let common_hits = Arc::new(AtomicUsize::new(0));
    let hd_hits = Arc::new(AtomicUsize::new(0));
    let fail_common_once = Arc::new(AtomicUsize::new(0));

    let (origin, seen) = serve({
        let target = target.clone();
        let gzl_v1 = gzl_v1.clone();
        let gzl_v2 = gzl_v2.clone();
        let gzl_v3 = gzl_v3.clone();
        let common_gzla = common_gzla.clone();
        let hd_gzla = hd_gzla.clone();
        let common_hits = Arc::clone(&common_hits);
        let hd_hits = Arc::clone(&hd_hits);
        let fail_common_once = Arc::clone(&fail_common_once);
        move |req| {
            let (path, _query) = req.path.split_once('?').unwrap_or((&req.path, ""));
            let pkg = |file: &str, bytes: &[u8]| {
                serde_json::json!({
                    "file": file,
                    "target": target,
                    "tier": "lite",
                    "size": bytes.len(),
                    "sha256": sha(bytes),
                    "url": format!("https://gizlet.io/assets/{file}"),
                    "assets": [
                        {
                            "name": "hd",
                            "file": format!("{id}-assets-hd.gzla"),
                            "mount": "assets/hd",
                            "size": hd_gzla.len(),
                            "sha256": sha(&hd_gzla),
                            "url": format!("https://gizlet.io/assets/{id}-assets-hd.gzla"),
                        },
                        {
                            "name": "common",
                            "file": format!("{id}-assets-common.gzla"),
                            "mount": "assets",
                            "size": common_gzla.len(),
                            "sha256": sha(&common_gzla),
                            "url": format!("https://gizlet.io/assets/{id}-assets-common.gzla"),
                        }
                    ]
                })
            };
            match (req.method.as_str(), path) {
                ("GET", "/api/v1/gizlets") => HttpResp::ok(
                    serde_json::json!({ "gizlets": [] }).to_string().into_bytes(),
                ),
                ("GET", "/api/v1/gizlets/github.com/gizlet/sky/install") => HttpResp::ok(
                    serde_json::json!({
                        "repo": "github.com/gizlet/sky",
                        "repository_id": 501,
                        "id": id,
                        "name": "Sky Merchant",
                        "kind": "app",
                        "category": "game",
                        "version": "1.0.0",
                        "tag": "v1.0.0",
                        "package": pkg("sky-1.0.0.gzl", &gzl_v1),
                    })
                    .to_string()
                    .into_bytes(),
                ),
                ("GET", "/api/v1/gizlets/gizlet.io/other/sky/install") => HttpResp::ok(
                    serde_json::json!({
                        "repo": "gizlet.io/other/sky",
                        "repository_id": 1_000_000_000_502u64,
                        "id": id,
                        "name": "Sky Merchant",
                        "kind": "app",
                        "category": "game",
                        "version": "1.2.0",
                        "tag": "v1.2.0",
                        "package": pkg("sky-1.2.0.gzl", &gzl_v3),
                    })
                    .to_string()
                    .into_bytes(),
                ),
                ("POST", "/api/v1/updates") => {
                    let body: serde_json::Value = serde_json::from_str(&req.body).unwrap();
                    assert_eq!(body["split"], serde_json::json!(true), "updates request must declare split: true");
                    let gizlets: Vec<_> = body["installed"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|one| {
                            let ver = one["version"].as_str().unwrap_or("");
                            if ver == "1.0.0" {
                                serde_json::json!({
                                    "repo": one["repo"],
                                    "repository_id": 501,
                                    "id": id,
                                    "installed": "1.0.0",
                                    "status": "update",
                                    "version": "1.1.0",
                                    "tag": "v1.1.0",
                                    "kind": "app",
                                    "category": "game",
                                    "channel": "stable",
                                    "package": pkg("sky-1.1.0.gzl", &gzl_v2),
                                })
                            } else if ver == "1.1.0" {
                                serde_json::json!({
                                    "repo": one["repo"],
                                    "repository_id": 501,
                                    "id": id,
                                    "installed": "1.1.0",
                                    "status": "update",
                                    "version": "1.2.0",
                                    "tag": "v1.2.0",
                                    "kind": "app",
                                    "category": "game",
                                    "channel": "stable",
                                    "package": pkg("sky-1.2.0.gzl", &gzl_v3),
                                })
                            } else {
                                serde_json::json!({
                                    "repo": one["repo"],
                                    "repository_id": one["repository_id"],
                                    "id": id,
                                    "installed": ver,
                                    "status": "current",
                                    "version": ver,
                                })
                            }
                        })
                        .collect();
                    HttpResp::ok(serde_json::json!({ "gizlets": gizlets }).to_string().into_bytes())
                }
                ("GET", "/assets/sky-1.0.0.gzl") => HttpResp::ok(gzl_v1.clone()),
                ("GET", "/assets/sky-1.1.0.gzl") => HttpResp::ok(gzl_v2.clone()),
                ("GET", "/assets/sky-1.2.0.gzl") => HttpResp::ok(gzl_v3.clone()),
                ("GET", p) if p == format!("/assets/{id}-assets-common.gzla") => {
                    common_hits.fetch_add(1, Ordering::SeqCst);
                    // On the very first download, truncate mid-stream once so curl exercises `-C -` `.part` resume!
                    if fail_common_once.fetch_add(1, Ordering::SeqCst) == 0 {
                        HttpResp {
                            status: 200,
                            body: common_gzla.clone(),
                            truncate_after: Some(common_gzla.len() / 2),
                        }
                    } else {
                        HttpResp::ok(common_gzla.clone())
                    }
                }
                ("GET", p) if p == format!("/assets/{id}-assets-hd.gzla") => {
                    hd_hits.fetch_add(1, Ordering::SeqCst);
                    HttpResp::ok(hd_gzla.clone())
                }
                _ => HttpResp::not_found(),
            }
        }
    });

    // Enable plain HTTP mirror for this test process when calling Store directly.
    std::env::set_var("GIZLET_MIRROR", &origin);
    std::env::set_var("GIZLET_TIER", "lite");
    let library = Library::new(prefix.clone());
    let store = Store::new(&library);

    // 0. Lists query includes `split=1`.
    store.featured().unwrap();
    assert!(
        seen.lock().unwrap().iter().any(|s| s.path.starts_with("/api/v1/gizlets?") && s.path.contains("split=1")),
        "featured/list queries must include split=1"
    );

    // 1. Fresh Store install: downloads code .gzl + both .gzla packs (with .part resume on common.gzla),
    //    reports combined progress, preserves sibling files in store/downloads/, and records Origin.assets.
    let mut progress_events = Vec::new();
    let app_v1 = store
        .install(&library, "github.com/gizlet/sky", Some(Channel::Stable), &mut |p| {
            progress_events.push(p);
        })
        .unwrap();
    assert_eq!(app_v1.manifest.version, "1.0.0");
    assert!(
        seen.lock().unwrap().iter().any(|s| s.path.contains("/install?") && s.path.contains("split=1")),
        "/install must include split=1"
    );
    assert!(
        seen.lock().unwrap().iter().any(|s| s.path.ends_with("-assets-common.gzla") && s.range.is_some()),
        "common.gzla should have resumed via Range after mid-stream truncation"
    );
    let expected_total = (gzl_v1.len() + common_gzla.len() + hd_gzla.len()) as u64;
    assert!(
        progress_events.contains(&Progress::Downloading(expected_total, expected_total)),
        "expected combined total progress {expected_total}, got {progress_events:?}"
    );
    assert!(progress_events.contains(&Progress::Installing));
    assert_eq!(fs::read(app_v1.dir.join("assets/game.pak")).unwrap(), big_pak);
    assert_eq!(fs::read(app_v1.dir.join("assets/hd/tex.bin")).unwrap(), hd_tex);
    assert!(!app_v1.dir.join("assets/asset.json").exists());
    assert!(!app_v1.dir.join("assets/CHECKSUMS").exists());
    assert!(app_v1.dir.join(".gizlet/assets/common.CHECKSUMS").is_file());
    assert!(app_v1.dir.join(".gizlet/assets/hd.CHECKSUMS").is_file());

    let origin_v1 = store.origin(id).unwrap();
    let origin_assets = origin_v1.assets.as_ref().expect("Origin.assets persisted");
    assert_eq!(origin_assets.len(), 2);
    assert!(origin_assets.iter().any(|a| a.name == "common"));
    assert!(origin_assets.iter().any(|a| a.name == "hd"));

    let common_ino_v1 = fs::metadata(app_v1.dir.join("assets/game.pak")).unwrap().ino();
    let hd_ino_v1 = fs::metadata(app_v1.dir.join("assets/hd/tex.bin")).unwrap().ino();

    // 2. Code-only update v1.0.0 -> v1.1.0: ZERO HTTP downloads for both .gzla packs + identical inodes!
    let common_hits_before = common_hits.load(Ordering::SeqCst);
    let hd_hits_before = hd_hits.load(Ordering::SeqCst);
    let updates = store.updates(&library).unwrap();
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].version.as_deref(), Some("1.1.0"));
    let mut upd_progress = Vec::new();
    let app_v2 = store
        .upgrade(&library, &updates[0], &mut |p| upd_progress.push(p))
        .unwrap();
    assert_eq!(app_v2.manifest.version, "1.1.0");
    assert_eq!(common_hits.load(Ordering::SeqCst), common_hits_before, "common.gzla must transfer 0 B");
    assert_eq!(hd_hits.load(Ordering::SeqCst), hd_hits_before, "hd.gzla must transfer 0 B");
    assert!(
        upd_progress.contains(&Progress::Downloading(gzl_v2.len() as u64, gzl_v2.len() as u64)),
        "code-only update progress should equal code .gzl size only: {upd_progress:?}"
    );
    assert_eq!(fs::metadata(app_v2.dir.join("assets/game.pak")).unwrap().ino(), common_ino_v1);
    assert_eq!(fs::metadata(app_v2.dir.join("assets/hd/tex.bin")).unwrap().ino(), hd_ino_v1);

    // 3. Tamper one file inside `assets/hd/`, then update v1.1.0 -> v1.2.0:
    //    `common` is STILL reused (0 B, same inode!), while `hd` is seamlessly re-downloaded and repaired!
    fs::write(app_v2.dir.join("assets/hd/tex.bin"), b"corrupted").unwrap();
    let updates2 = store.updates(&library).unwrap();
    assert_eq!(updates2[0].version.as_deref(), Some("1.2.0"));
    let app_v3 = store.upgrade(&library, &updates2[0], &mut |_| {}).unwrap();
    assert_eq!(app_v3.manifest.version, "1.2.0");
    assert_eq!(common_hits.load(Ordering::SeqCst), common_hits_before, "untouched common.gzla still reused (0 B)");
    assert_eq!(hd_hits.load(Ordering::SeqCst), hd_hits_before + 1, "tampered hd.gzla must fall back to download");
    assert_eq!(fs::metadata(app_v3.dir.join("assets/game.pak")).unwrap().ino(), common_ino_v1);
    assert_eq!(fs::read(app_v3.dir.join("assets/hd/tex.bin")).unwrap(), hd_tex);

    // 4. Same-ID cross-repo replacement (github.com/gizlet/sky -> gizlet.io/other/sky):
    //    Never rejected, keeps saves, overwrites origins.json, AND reuses both identical assets (0 B)!
    let saves = library.saves(id);
    fs::create_dir_all(&saves).unwrap();
    fs::write(saves.join("slot.sav"), b"my-save").unwrap();
    let common_hits_cross = common_hits.load(Ordering::SeqCst);
    let hd_hits_cross = hd_hits.load(Ordering::SeqCst);
    let cross = store
        .install(&library, "gizlet.io/other/sky", Some(Channel::Stable), &mut |_| {})
        .unwrap();
    assert_eq!(cross.manifest.version, "1.2.0");
    assert_eq!(store.origin(id).unwrap().repo, "gizlet.io/other/sky");
    assert_eq!(fs::read(saves.join("slot.sav")).unwrap(), b"my-save");
    assert_eq!(common_hits.load(Ordering::SeqCst), common_hits_cross, "cross-repo same-ID reuses common.gzla");
    assert_eq!(hd_hits.load(Ordering::SeqCst), hd_hits_cross, "cross-repo same-ID reuses hd.gzla");

    // 5. Wi-Fi `install_file_from` with sibling `.gzla` files records `Origin.assets` and cleans temp copies.
    let sideload_dir = dir.0.join("sideload");
    fs::create_dir_all(&sideload_dir).unwrap();
    let gzl_path = sideload_dir.join("sky-1.0.0.gzl");
    let common_path = sideload_dir.join(format!("{id}-assets-common.gzla"));
    let hd_path = sideload_dir.join(format!("{id}-assets-hd.gzla"));
    fs::write(&gzl_path, &gzl_v1).unwrap();
    fs::write(&common_path, &common_gzla).unwrap();
    fs::write(&hd_path, &hd_gzla).unwrap();
    let wifi_origin = FileOrigin {
        repo: "github.com/gizlet/sky".into(),
        category: Some("game".into()),
        platform: None,
        tags: None,
        repository_id: Some(501),
        version: "1.0.0".into(),
        tag: Some("v1.0.0".into()),
        sha256: sha(&gzl_v1),
        channel: Some("stable".into()),
        assets: None,
    };
    let wifi_app = store.install_file_from(&library, &gzl_path, &wifi_origin).unwrap();
    assert_eq!(wifi_app.manifest.version, "1.0.0");
    assert_eq!(store.origin(id).unwrap().assets.as_ref().unwrap().len(), 2);

    std::env::remove_var("GIZLET_MIRROR");
    std::env::remove_var("GIZLET_TIER");

    // 6. CLI `gizlet install` sideloading:
    //    a) Auto-discovers sibling `<id>-assets-<name>.gzla` beside the `.gzl`
    let cli_prefix = dir.0.join("cli-prefix");
    fs::create_dir_all(&cli_prefix).unwrap();
    let out = ok(cli(&cli_prefix, &origin, &["install", gzl_path.to_str().unwrap()]));
    assert!(out.contains(id), "{out}");
    assert_eq!(
        fs::read(cli_prefix.join(format!("device/packages/apps/{id}/assets/game.pak"))).unwrap(),
        big_pak
    );

    //    b) Explicit `.gzla` arguments from a separate folder also work!
    let alt_dir = dir.0.join("alt-gzl");
    fs::create_dir_all(&alt_dir).unwrap();
    let lonely_gzl = alt_dir.join("lonely-v2.gzl");
    fs::write(&lonely_gzl, &gzl_v2).unwrap();
    let cli_prefix2 = dir.0.join("cli-prefix-2");
    fs::create_dir_all(&cli_prefix2).unwrap();
    // Without sibling or explicit .gzla -> fails cleanly
    assert!(!cli(&cli_prefix2, &origin, &["install", lonely_gzl.to_str().unwrap()]).status.success());
    // With explicit .gzla args (in reverse order) -> succeeds!
    ok(cli(
        &cli_prefix2,
        &origin,
        &[
            "install",
            lonely_gzl.to_str().unwrap(),
            hd_path.to_str().unwrap(),
            common_path.to_str().unwrap(),
        ],
    ));
    assert_eq!(
        fs::read(cli_prefix2.join(format!("device/packages/apps/{id}/assets/hd/tex.bin"))).unwrap(),
        hd_tex
    );
}
