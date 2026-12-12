//! Update channels from the shell, against a stand-in for gizlet.io that answers as the Store
//! does since 2.5: `gizlet store install`, `channel`, `updates` and `upgrade`, switching a
//! gizlet to dev and back to an older stable release, and one with only development releases.
//! A hosted gizlet (`gizlet.io/<owner>/<slug>`) installs and updates the same way under its key.
//! `GIZLET_MIRROR` points the Store's HTTP client and downloads at the test's local server.
#![cfg(all(unix, not(feature = "gizlet-os")))]

use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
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
    body: String,
}

/// The releases each repository has, oldest first: (version, package).
type Releases = BTreeMap<String, Vec<(String, Vec<u8>)>>;

fn sha(data: &[u8]) -> String {
    Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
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
    out.extend_from_slice(&[0, 0]);
    out
}

/// A package of the app `id` at `version` for this computer.
fn package(id: &str, version: &str) -> Vec<u8> {
    let manifest = serde_json::json!({
        "schema": 1, "id": id, "name": id, "version": version, "runtime": 1,
        "target": gizlet_launcher::apps::device_target(), "tier": "lite", "entry": "bin/hello",
    }).to_string();
    let exe: &[u8] = b"#!/bin/sh\necho hello\n";
    let mut files: Vec<(&str, &[u8], u32)> = vec![("manifest.json", manifest.as_bytes(), 0o100644), ("bin/hello", exe, 0o100755)];
    let sums: String = files.iter().map(|(n, d, _)| format!("{}  {n}\n", sha(d))).collect();
    files.push(("CHECKSUMS", sums.as_bytes(), 0o100644));
    zip(&files)
}

fn is_dev(version: &str) -> bool {
    version.contains('-')
}

/// The release a channel installs: the newest stable one, or on dev the newest of all
/// (these fixtures list releases in SemVer order).
fn on_channel<'a>(releases: &'a [(String, Vec<u8>)], channel: &str) -> Option<&'a (String, Vec<u8>)> {
    releases.iter().rev().find(|(version, _)| channel == "dev" || !is_dev(version))
}

/// GitHub's id for a repository; Gizlet's, from 10^12 up, for a hosted gizlet.
fn repository_id(repo: &str) -> u64 {
    if repo.starts_with("gizlet.io/") { 1_000_000_000_042 } else { 7 }
}

fn offer(repo: &str, (version, data): &(String, Vec<u8>)) -> serde_json::Value {
    let name = repo.rsplit('/').next().unwrap();
    serde_json::json!({
        "repo": repo, "repository_id": repository_id(repo), "id": format!("dev.example.{name}"), "name": name, "kind": "app",
        "category": "game", "version": version, "tag": format!("v{version}"),
        "package": { "file": "x.gzl", "target": gizlet_launcher::apps::device_target(), "tier": "lite",
            "size": data.len(), "sha256": sha(data), "url": format!("https://gizlet.io/assets/{repo}/v{version}/x.gzl") },
    })
}

/// Repositories whose older releases needed root, with the lowest version that does not.
const ROOTED: [(&str, &str); 1] = [("github.com/fixture/rooted", "1.1.0")];

/// Answers as gizlet.io 2.5 does: `channel` on install, updates and lists; stable without it.
fn answer(request: &Seen, releases: &Releases) -> (u16, Vec<u8>) {
    let json = |status: u16, value: serde_json::Value| (status, value.to_string().into_bytes());
    let not_found = || json(404, serde_json::json!({ "error": { "code": "not_found", "message": "no stable release yet" } }));
    let (path, query) = request.path.split_once('?').unwrap_or((&request.path, ""));
    let channel = query.split('&').find_map(|kv| kv.strip_prefix("channel=")).unwrap_or("stable");
    match (request.method.as_str(), path) {
        ("GET", "/api/v1/resolve") => {
            let repo = query.split("url=").nth(1).unwrap().replace("%2F", "/");
            json(200, serde_json::json!({ "repo": repo }))
        }
        ("GET", "/api/v1/gizlets") if query.contains("q=rank") => {
            let entry = |repo: &str, fame: u64, day: u8| serde_json::json!({
                "repo": repo, "id": "dev.example.same", "name": repo, "fame": fame,
                "updated_at": format!("2026-12-{day:02}T00:00:00.000Z"),
            });
            let both = entry("github.com/fixture/both", 90, 5);
            let gizlets = if query.contains("target=aarch64-unknown-linux-musl") {
                vec![entry("github.com/fixture/first", 100, 1), both, entry("github.com/fixture/a", 90, 4)]
            } else {
                vec![both, entry("gizlet.io/fixture/a", 90, 4), entry("github.com/fixture/zero", 0, 9)]
            };
            json(200, serde_json::json!({ "gizlets": gizlets }))
        }
        ("GET", "/api/v1/gizlets") => {
            let gizlets: Vec<_> = releases.iter()
                .filter(|(_, r)| channel == "dev" || on_channel(r, "stable").is_some())
                .map(|(repo, r)| {
                    let shown = on_channel(r, "stable").or_else(|| on_channel(r, "dev")).unwrap();
                    let dev = on_channel(r, "dev").filter(|d| is_dev(&d.0));
                    serde_json::json!({ "repo": repo, "id": offer(repo, shown)["id"], "name": repo, "version": shown.0,
                        "channels": { "stable": on_channel(r, "stable").map(|s| serde_json::json!({ "version": s.0 })),
                                      "dev": dev.map(|d| serde_json::json!({ "version": d.0 })) } })
                })
                .collect();
            json(200, serde_json::json!({ "gizlets": gizlets }))
        }
        ("GET", p) if p.ends_with("/install") => {
            let repo = p.trim_start_matches("/api/v1/gizlets/").trim_end_matches("/install");
            match releases.get(repo).and_then(|r| on_channel(r, channel)) {
                Some(release) => json(200, offer(repo, release)),
                None => not_found(),
            }
        }
        ("GET", p) if p.starts_with("/api/v1/gizlets/") => {
            let repo = p.trim_start_matches("/api/v1/gizlets/");
            let Some(r) = releases.get(repo) else { return not_found() };
            let stable = on_channel(r, "stable");
            let dev = on_channel(r, "dev").filter(|d| is_dev(&d.0));
            let shown = stable.or(dev).unwrap();
            json(200, serde_json::json!({ "repo": repo, "id": offer(repo, shown)["id"], "name": repo, "version": shown.0,
                "description": null, "category": "game", "color": null, "license": null, "device_icon_url": null,
                "device_cover_url": null, "updated_at": null,
                "channels": { "stable": stable.map(|s| serde_json::json!({ "version": s.0, "tag": format!("v{}", s.0) })),
                              "dev": dev.map(|d| serde_json::json!({ "version": d.0, "tag": format!("v{}", d.0) })) } }))
        }
        ("POST", "/api/v1/updates") => {
            let body: serde_json::Value = serde_json::from_str(&request.body).unwrap();
            let gizlets: Vec<_> = body["installed"].as_array().unwrap().iter().map(|one| {
                let repo = one["repo"].as_str().unwrap();
                let installed = one["version"].as_str().unwrap();
                let channel = one["channel"].as_str().unwrap_or("stable");
                let release = releases.get(repo).and_then(|r| on_channel(r, channel));
                let mut status = serde_json::json!({ "repo": repo, "repository_id": repository_id(repo), "id": one["id"], "installed": installed, "channel": channel });
                // gizlet.io's src/no-root.ts: the lowest version that runs without root, for gizlets that needed it.
                if let Some(min) = ROOTED.iter().find(|(r, _)| *r == repo).map(|(_, min)| *min) {
                    status["min_unprivileged"] = min.into();
                }
                match release {
                    Some(release) if release.0 != installed => {
                        let fields = offer(repo, release);
                        status["status"] = "update".into();
                        status["version"] = fields["version"].clone();
                        status["tag"] = fields["tag"].clone();
                        status["kind"] = "app".into();
                        status["package"] = fields["package"].clone();
                        // These fixtures' stable releases are older than their dev ones.
                        if is_dev(installed) && !is_dev(&release.0) {
                            status["downgrade"] = true.into();
                        }
                    }
                    _ => {
                        status["status"] = "current".into();
                        status["version"] = installed.into();
                    }
                }
                status
            }).collect();
            json(200, serde_json::json!({ "gizlets": gizlets }))
        }
        ("GET", p) if p.starts_with("/assets/") => {
            // /assets/<repo>/v<version>/x.gzl
            let rest = p.trim_start_matches("/assets/");
            let (repo, _file) = rest.rsplit_once('/').unwrap();
            let (repo, tag) = repo.rsplit_once('/').unwrap();
            let found = releases.get(repo).and_then(|r| r.iter().find(|(v, _)| format!("v{v}") == tag));
            match found {
                Some((_, data)) => (200, data.clone()),
                None => not_found(),
            }
        }
        _ => json(404, serde_json::json!({ "error": { "code": "not_found", "message": "Not found" } })),
    }
}

fn handle(mut stream: TcpStream, seen: &Mutex<Vec<Seen>>, releases: &Releases) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut parts = line.split_whitespace();
    let (method, path) = (parts.next().unwrap_or_default().to_string(), parts.next().unwrap_or_default().to_string());
    let mut length = 0;
    loop {
        let mut header = String::new();
        reader.read_line(&mut header)?;
        let header = header.trim_end();
        if header.is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse().unwrap_or(0);
            }
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    let request = Seen { method, path, body: String::from_utf8_lossy(&body).into_owned() };
    seen.lock().unwrap().push(request.clone());
    let (status, reply) = answer(&request, releases);
    write!(stream, "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", reply.len())?;
    stream.write_all(&reply)
}

fn cli(root: &Path, origin: &str, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_gizlet-cli"))
        .args(args)
        .env("GIZLET_PREFIX", root)
        .env("GIZLET_MIRROR", origin)
        .output()
        .unwrap()
}

fn ok(output: Output) -> String {
    assert!(output.status.success(), "{output:?}");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Starts the stand-in for gizlet.io with `releases`; returns its local origin and request log.
fn serve(releases: Releases) -> (String, Arc<Mutex<Vec<Seen>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let origin = format!("http://127.0.0.1:{port}");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let _ = handle(stream, &log, &releases);
        }
    });
    (origin, seen)
}

#[test]
fn search_ranks_the_union_of_handheld_targets_by_fame() {
    let dir = TestDir(std::env::temp_dir().join(format!("gizlet-store-rank-{}", std::process::id())));
    let (origin, seen) = serve(Releases::new());
    let found = ok(Command::new(env!("CARGO_BIN_EXE_gizlet-cli"))
        .args(["store", "search", "rank"])
        .env("GIZLET_PREFIX", &dir.0)
        .env("GIZLET_MIRROR", origin)
        .env("GIZLET_TARGET", "aarch64-unknown-linux-gnu")
        .output().unwrap());
    let log = seen.lock().unwrap();
    let requests: Vec<_> = log.iter().filter(|r| r.path.starts_with("/api/v1/gizlets?")).collect();
    assert_eq!(requests.len(), 2);
    assert!(requests.iter().all(|r| !r.path.contains("sort=")));
    assert_eq!(found.lines().map(|line| line.split('\t').next().unwrap()).collect::<Vec<_>>(), [
        "github.com/fixture/first", "github.com/fixture/both", "github.com/fixture/a",
        "gizlet.io/fixture/a", "github.com/fixture/zero",
    ]);
}

#[test]
fn each_gizlet_follows_its_own_channel() {
    let dir = TestDir(std::env::temp_dir().join(format!("gizlet-store-channels-{}", std::process::id())));
    let _ = fs::remove_dir_all(&dir.0);
    fs::create_dir_all(&dir.0).unwrap();
    let mut releases = Releases::new();
    let both = "github.com/fixture/both";
    releases.insert(both.into(), ["1.0.0", "1.1.0-dev.3"].map(|v| (v.to_string(), package("dev.example.both", v))).to_vec());
    let early = "github.com/fixture/early";
    releases.insert(early.into(), vec![("0.1.0-dev.12".to_string(), package("dev.example.early", "0.1.0-dev.12"))]);
    let (origin, seen) = serve(releases);
    let requests = |path: &str| seen.lock().unwrap().iter().filter(|s| s.path.starts_with(path)).cloned().collect::<Vec<_>>();
    let origins = || -> serde_json::Value { serde_json::from_slice(&fs::read(dir.0.join("device/store/origins.json")).unwrap()).unwrap() };
    let version = |id: &str| -> String {
        let manifest: serde_json::Value = serde_json::from_slice(&fs::read(dir.0.join(format!("device/packages/apps/{id}/manifest.json"))).unwrap()).unwrap();
        manifest["version"].as_str().unwrap().to_string()
    };

    // A new install follows stable, asked as before channels.
    ok(cli(&dir.0, &origin, &["store", "install", both]));
    assert_eq!(version("dev.example.both"), "1.0.0");
    assert!(requests(&format!("/api/v1/gizlets/{both}/install")).iter().all(|r| !r.path.contains("channel=")));
    assert_eq!(origins()["dev.example.both"]["channel"], "stable");
    assert_eq!(ok(cli(&dir.0, &origin, &["store", "channel", "dev.example.both"])).trim(), "stable");

    // Switched to dev, it is checked at once and offered the development release.
    let out = ok(cli(&dir.0, &origin, &["store", "channel", "dev.example.both", "dev"]));
    assert!(out.contains("follows the dev channel") && out.contains("an update: 1.0.0 -> 1.1.0-dev.3"), "{out}");
    let asked = requests("/api/v1/updates").pop().unwrap();
    let body: serde_json::Value = serde_json::from_str(&asked.body).unwrap();
    assert_eq!(body["installed"][0]["channel"], "dev");
    let out = ok(cli(&dir.0, &origin, &["store", "upgrade", "dev.example.both"]));
    assert!(out.contains("updated dev.example.both 1.0.0 -> 1.1.0-dev.3"), "{out}");
    assert_eq!(origins()["dev.example.both"]["channel"], "dev");
    assert!(ok(cli(&dir.0, &origin, &["store", "updates"])).contains("up to date"));

    // Back on stable: the older stable release replaces the development one.
    let out = ok(cli(&dir.0, &origin, &["store", "channel", "dev.example.both", "stable"]));
    assert!(out.contains("back to stable: 1.1.0-dev.3 -> 1.0.0"), "{out}");
    assert!(ok(cli(&dir.0, &origin, &["store", "updates"])).contains("1.1.0-dev.3 -> 1.0.0\tdev.example.both\tback to stable"));
    ok(cli(&dir.0, &origin, &["store", "upgrade"]));
    assert_eq!(version("dev.example.both"), "1.0.0");
    assert_eq!(origins()["dev.example.both"]["channel"], "stable");

    // A gizlet with only development releases is listed, installs from dev and follows it.
    let found = ok(cli(&dir.0, &origin, &["store", "search", "fixture"]));
    assert!(found.contains(&format!("{early}\t0.1.0-dev.12\t{early}\tdev only")), "{found}");
    assert!(requests("/api/v1/gizlets?").iter().all(|r| r.path.contains("&channel=dev")));
    ok(cli(&dir.0, &origin, &["store", "install", early]));
    assert_eq!(version("dev.example.early"), "0.1.0-dev.12");
    assert_eq!(origins()["dev.example.early"]["channel"], "dev");
    // On stable without a stable release, the development release stays.
    let out = ok(cli(&dir.0, &origin, &["store", "channel", "dev.example.early", "stable"]));
    assert!(out.contains("no stable release yet: 0.1.0-dev.12 stays"), "{out}");
    assert!(ok(cli(&dir.0, &origin, &["store", "updates"])).contains("up to date"));
    assert_eq!(version("dev.example.early"), "0.1.0-dev.12");

    // A channel that is not one is refused, and so is a gizlet that is not from the Store.
    assert!(!cli(&dir.0, &origin, &["store", "channel", "dev.example.both", "beta"]).status.success());
    assert!(!cli(&dir.0, &origin, &["store", "channel", "dev.example.none", "dev"]).status.success());
}

#[test]
fn a_hosted_gizlet_installs_and_updates_under_its_key() {
    let dir = TestDir(std::env::temp_dir().join(format!("gizlet-store-hosted-{}", std::process::id())));
    let _ = fs::remove_dir_all(&dir.0);
    fs::create_dir_all(&dir.0).unwrap();
    let hosted = "gizlet.io/fixture-dev/rocket-snail";
    let mut releases = Releases::new();
    releases.insert(hosted.into(), ["0.1.0", "0.2.0-dev.9"].map(|v| (v.to_string(), package("dev.example.rocket-snail", v))).to_vec());
    let (origin, seen) = serve(releases);
    let requests = |path: &str| seen.lock().unwrap().iter().filter(|s| s.path.starts_with(path)).cloned().collect::<Vec<_>>();
    let origins = || -> serde_json::Value { serde_json::from_slice(&fs::read(dir.0.join("device/store/origins.json")).unwrap()).unwrap() };

    // Search asks for hosted gizlets too, and lists this one under its key.
    let found = ok(cli(&dir.0, &origin, &["store", "search", "snail"]));
    assert!(found.contains(hosted), "{found}");
    let asked = requests("/api/v1/gizlets?");
    assert!(!asked.is_empty() && asked.iter().all(|r| r.path.split(['?', '&']).any(|kv| kv == "hosted=1")), "{asked:?}");

    // Its page and its install go through the API under the key; the origin keeps it, with Gizlet's id.
    let info = ok(cli(&dir.0, &origin, &["store", "info", hosted]));
    assert!(info.contains(&format!("repository: {hosted}")), "{info}");
    ok(cli(&dir.0, &origin, &["store", "install", hosted]));
    assert!(!requests(&format!("/api/v1/gizlets/{hosted}/install")).is_empty());
    assert!(!requests(&format!("/assets/{hosted}/v0.1.0/")).is_empty());
    assert_eq!(origins()["dev.example.rocket-snail"]["repo"], hosted);
    assert_eq!(origins()["dev.example.rocket-snail"]["repository_id"], 1_000_000_000_042u64);

    // On dev, the update check sends the key unchanged, and the update installs from it.
    let out = ok(cli(&dir.0, &origin, &["store", "channel", "dev.example.rocket-snail", "dev"]));
    assert!(out.contains("an update: 0.1.0 -> 0.2.0-dev.9"), "{out}");
    let body: serde_json::Value = serde_json::from_str(&requests("/api/v1/updates").pop().unwrap().body).unwrap();
    assert_eq!(body["installed"][0]["repo"], hosted);
    assert_eq!(body["installed"][0]["repository_id"], 1_000_000_000_042u64);
    let out = ok(cli(&dir.0, &origin, &["store", "upgrade", "dev.example.rocket-snail"]));
    assert!(out.contains("updated dev.example.rocket-snail 0.1.0 -> 0.2.0-dev.9"), "{out}");
    assert_eq!(origins()["dev.example.rocket-snail"]["repo"], hosted);
    assert_eq!(origins()["dev.example.rocket-snail"]["version"], "0.2.0-dev.9");
}

#[test]
fn update_checks_keep_the_lowest_versions_that_run_without_root() {
    use gizlet_launcher::{apps::Library, store};
    let dir = TestDir(std::env::temp_dir().join(format!("gizlet-store-rooted-{}", std::process::id())));
    let _ = fs::remove_dir_all(&dir.0);
    fs::create_dir_all(&dir.0).unwrap();
    let (rooted, plain) = ("github.com/fixture/rooted", "github.com/fixture/plain");
    let mut releases = Releases::new();
    releases.insert(rooted.into(), ["1.0.0", "1.2.0-dev.1"].map(|v| (v.to_string(), package("dev.example.rooted", v))).to_vec());
    releases.insert(plain.into(), vec![("1.0.0".to_string(), package("dev.example.plain", "1.0.0"))]);
    let (origin, _seen) = serve(releases);
    let minimums = || store::Store::new(&Library::new(dir.0.clone())).minimums();

    ok(cli(&dir.0, &origin, &["store", "install", rooted]));
    ok(cli(&dir.0, &origin, &["store", "install", plain]));
    // Its stable release still needs root and there is no newer one: the check says so, and keeps the minimum.
    let checked = cli(&dir.0, &origin, &["store", "updates"]);
    let said = String::from_utf8_lossy(&checked.stderr);
    assert!(said.contains("dev.example.rooted: needs an update: 1.0.0 needed root; 1.1.0 and later run without it"), "{said}");
    assert!(!said.contains("dev.example.plain"), "{said}");
    assert!(ok(checked).contains("up to date"));
    let kept = minimums();
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert_eq!(kept["dev.example.rooted"], store::Minimum { repo: rooted.into(), version: "1.1.0".into() });
    assert!(store::needs_update("1.0.0", Some(&kept["dev.example.rooted"].version)));

    // The development release is above it: once installed, nothing needs an update, and the minimum stays known.
    ok(cli(&dir.0, &origin, &["store", "channel", "dev.example.rooted", "dev"]));
    ok(cli(&dir.0, &origin, &["store", "upgrade", "dev.example.rooted"]));
    let checked = cli(&dir.0, &origin, &["store", "updates"]);
    assert!(!String::from_utf8_lossy(&checked.stderr).contains("needs an update"), "{checked:?}");
    assert_eq!(minimums()["dev.example.rooted"].version, "1.1.0");
    assert!(!store::needs_update("1.2.0-dev.1", Some("1.1.0")));
}
