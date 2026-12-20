//! CLI & Store integration tests for Schema 3 runtimes, runner execution,
//! Store dependency auto-install, atomic abort, local `.gzl` resolution (`--dev` and stable),
//! runtime updates (`store updates` / `store upgrade`), and refcount GC.
#![cfg(all(unix, not(feature = "gizlet-os")))]

use sha2::{Digest, Sha256};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};

static ENV_LOCK: Mutex<()> = Mutex::new(());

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

fn make_gzl(files: &[(&str, &[u8], u32)]) -> Vec<u8> {
    let mut all = files.to_vec();
    let sums: String = all.iter().map(|(n, d, _)| format!("{}  {n}\n", sha(d))).collect();
    all.push(("CHECKSUMS", sums.as_bytes(), 0o100644));
    zip(&all)
}

fn serve<F>(handler: F) -> (String, Arc<Mutex<Vec<Seen>>>)
where
    F: Fn(&Seen) -> (u16, Vec<u8>) + Send + Sync + 'static,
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
    F: Fn(&Seen) -> (u16, Vec<u8>),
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
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                length = v.trim().parse().unwrap_or(0);
            }
        }
    }
    let mut body = vec![0u8; length];
    if length > 0 {
        let _ = reader.read_exact(&mut body);
    }
    let request = Seen { method, path, body: String::from_utf8_lossy(&body).into_owned() };
    seen.lock().unwrap().push(request.clone());
    let (status, payload) = handler(&request);
    let reason = if status == 200 { "OK" } else { "Not Found" };
    let ctype = if payload.starts_with(b"PK") { "application/octet-stream" } else { "application/json" };
    let head = format!("HTTP/1.1 {status} {reason}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", payload.len());
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(&payload);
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
    assert!(output.status.success(), "stdout: {}\nstderr: {}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn cli_store_and_local_gzl_runtimes_updates_execution_and_gc() {
    let dir = TestDir(std::env::temp_dir().join(format!("gizlet-cli-runtimes-{}", std::process::id())));
    let _ = fs::remove_dir_all(&dir.0);
    let prefix = dir.0.join("prefix");
    fs::create_dir_all(&prefix).unwrap();
    let target = gizlet_launcher::apps::device_target();

    let runner_script = b"#!/bin/sh
echo \"CMD:$*\"
echo \"APP_ID=$GIZLET_APP_ID\"
echo \"RUNNER_ROOT=$GIZLET_RUNNER_ROOT\"
echo \"PAYLOAD_ROOT=${GIZLET_PAYLOAD_ROOT:-none}\"
echo \"RUNTIME_1=$GIZLET_RUNTIME_1\"
echo \"RUNTIMES_JSON=$GIZLET_RUNTIMES_JSON\"
";
    let make_runner = |ver: &str| {
        let m = serde_json::json!({
            "schema": 3, "kind": "runtime", "id": "io.gizlet.cli-runner", "name": "CLI Runner",
            "version": ver, "runtime": 1, "target": target, "tier": "lite",
            "entry": "bin/run-it", "rootfs": "runner.sqfs"
        }).to_string();
        make_gzl(&[
            ("manifest.json", m.as_bytes(), 0o100644),
            ("bin/run-it", runner_script, 0o100755),
            ("runner.sqfs", b"sqsh", 0o100644),
        ])
    };
    let runner_dev_1 = make_runner("1.0.0-dev.1");
    let runner_dev_2 = make_runner("1.0.0-dev.2");
    let runner_stable = make_runner("1.0.0");

    let engine_gzl = make_gzl(&[
        ("manifest.json", serde_json::json!({
            "schema": 3, "kind": "runtime", "id": "io.gizlet.cli-engine", "name": "CLI Engine",
            "version": "1.0.0", "runtime": 1, "target": target, "tier": "lite",
            "rootfs": "engine.sqfs", "mount_names": ["clie"]
        }).to_string().as_bytes(), 0o100644),
        ("engine.sqfs", b"sqsh", 0o100644),
    ]);

    // A damaged runtime archive whose internal CHECKSUMS fails verification.
    let bad_rt_gzl = {
        let m = serde_json::json!({
            "schema": 3, "kind": "runtime", "id": "io.gizlet.cli-bad", "name": "Bad RT",
            "version": "1.0.0", "runtime": 1, "target": target, "tier": "lite", "rootfs": "rt.sqfs"
        }).to_string();
        zip(&[
            ("manifest.json", m.as_bytes(), 0o100644),
            ("rt.sqfs", b"sqsh", 0o100644),
            ("CHECKSUMS", format!("{}  manifest.json\n{}  rt.sqfs\n", sha(m.as_bytes()), "0".repeat(64)).as_bytes(), 0o100644),
        ])
    };

    let make_app = |id: &str| make_gzl(&[
        ("manifest.json", serde_json::json!({
            "schema": 3, "kind": "app", "id": id, "name": id,
            "category": "game", "platform": "portmaster",
            "version": "1.0.0", "runtime": 1, "target": target, "tier": "lite",
            "runner": "github.com/gizlet/cli-runner",
            "runtimes": ["github.com/gizlet/cli-engine"],
            "payload": "game.sqfs", "entry": "start.sh", "args": ["--fast", "--width=640"]
        }).to_string().as_bytes(), 0o100644),
        ("game.sqfs", b"sqsh", 0o100644),
    ]);
    let app_a_gzl = make_app("dev.example.cli-app");
    let app_b_gzl = make_app("dev.example.cli-app-two");
    let local_app_path = dir.0.join("app.gzl");
    fs::write(&local_app_path, &app_a_gzl).unwrap();
    let local_b_path = dir.0.join("app-b.gzl");
    fs::write(&local_b_path, &app_b_gzl).unwrap();

    let (origin, seen) = serve({
        let runner_dev_1 = runner_dev_1.clone();
        let runner_dev_2 = runner_dev_2.clone();
        let runner_stable = runner_stable.clone();
        let engine_gzl = engine_gzl.clone();
        let bad_rt_gzl = bad_rt_gzl.clone();
        let app_a_gzl = app_a_gzl.clone();
        let target = target.clone();
        move |req| {
            let (path, query) = req.path.split_once('?').unwrap_or((&req.path, ""));
            let pkg = |file: &str, bytes: &[u8]| serde_json::json!({
                "file": file, "target": target, "tier": "lite",
                "size": bytes.len(), "sha256": sha(bytes), "url": format!("https://gizlet.io/assets/{file}")
            });
            let rt_entry = |repo: &str, id: &str, ver: &str, file: &str, bytes: &[u8]| serde_json::json!({
                "repo": repo, "repository_id": 200, "id": id, "version": ver, "tag": format!("v{ver}"),
                "url": format!("https://gizlet.io/assets/{file}"), "sha256": sha(bytes), "size": bytes.len(),
            });
            match (req.method.as_str(), path) {
                ("GET", "/assets/runner-dev1.gzl") => (200, runner_dev_1.clone()),
                ("GET", "/assets/runner-dev2.gzl") => (200, runner_dev_2.clone()),
                ("GET", "/assets/runner-stable.gzl") => (200, runner_stable.clone()),
                ("GET", "/assets/engine.gzl") => (200, engine_gzl.clone()),
                ("GET", "/assets/bad-rt.gzl") => (200, bad_rt_gzl.clone()),
                ("GET", "/assets/app-a.gzl") => (200, app_a_gzl.clone()),
                ("GET", "/api/v1/resolve") => {
                    let repo = query.split("url=").nth(1).unwrap_or("").replace("%2F", "/");
                    (200, serde_json::json!({ "repo": repo }).to_string().into_bytes())
                }
                ("GET", "/api/v1/gizlets/github.com/gizlet/broken-app/install") => (200, serde_json::json!({
                    "repo": "github.com/gizlet/broken-app", "repository_id": 199, "id": "dev.example.broken",
                    "name": "Broken", "kind": "app", "category": "game", "version": "1.0.0", "tag": "v1.0.0",
                    "package": pkg("app-a.gzl", &app_a_gzl),
                    "runtimes": [
                        rt_entry("github.com/gizlet/cli-runner", "io.gizlet.cli-runner", "1.0.0", "runner-stable.gzl", &runner_stable),
                        rt_entry("github.com/gizlet/cli-bad", "io.gizlet.cli-bad", "1.0.0", "bad-rt.gzl", &bad_rt_gzl),
                    ]
                }).to_string().into_bytes()),
                ("GET", "/api/v1/gizlets/github.com/gizlet/cli-runner/install") => {
                    if !query.contains("channel=dev") {
                        return (404, serde_json::json!({"error":{"code":"not_found","message":"no stable release"}}).to_string().into_bytes());
                    }
                    (200, serde_json::json!({
                        "repo": "github.com/gizlet/cli-runner", "repository_id": 201, "id": "io.gizlet.cli-runner",
                        "name": "CLI Runner", "kind": "runtime", "category": null, "version": "1.0.0-dev.1", "tag": "v1.0.0-dev.1",
                        "package": pkg("runner-dev1.gzl", &runner_dev_1),
                    }).to_string().into_bytes())
                }
                ("GET", "/api/v1/gizlets/github.com/gizlet/cli-engine/install") => (200, serde_json::json!({
                    "repo": "github.com/gizlet/cli-engine", "repository_id": 202, "id": "io.gizlet.cli-engine",
                    "name": "CLI Engine", "kind": "runtime", "category": null, "version": "1.0.0", "tag": "v1.0.0",
                    "package": pkg("engine.gzl", &engine_gzl),
                }).to_string().into_bytes()),
                ("POST", "/api/v1/updates") => {
                    let body: serde_json::Value = serde_json::from_str(&req.body).unwrap();
                    let gizlets: Vec<_> = body["installed"].as_array().unwrap().iter().map(|one| {
                        if one["id"] == "io.gizlet.cli-runner" && one["channel"] == "dev" && one["version"] == "1.0.0-dev.1" {
                            serde_json::json!({
                                "repo": one["repo"], "repository_id": 201, "id": "io.gizlet.cli-runner",
                                "installed": "1.0.0-dev.1", "status": "update", "version": "1.0.0-dev.2", "tag": "v1.0.0-dev.2",
                                "kind": "runtime", "name": "CLI Runner", "channel": "dev",
                                "package": pkg("runner-dev2.gzl", &runner_dev_2),
                            })
                        } else {
                            serde_json::json!({ "repo": one["repo"], "repository_id": one["repository_id"], "id": one["id"], "installed": one["version"], "status": "current", "version": one["version"] })
                        }
                    }).collect();
                    (200, serde_json::json!({ "gizlets": gizlets }).to_string().into_bytes())
                }
                _ => (404, serde_json::json!({"error":{"code":"not_found","message":"not found"}}).to_string().into_bytes()),
            }
        }
    });

    // 1. Atomic abort on bad runtime checksum inside Store install leaves zero runtimes & zero apps.
    let fail = cli(&prefix, &origin, &["store", "install", "https://github.com/gizlet/broken-app"]);
    assert!(!fail.status.success());
    assert!(!prefix.join("device/packages/runtimes/io.gizlet.cli-runner").exists());
    assert!(!prefix.join("device/packages/apps/dev.example.broken").exists());

    // 2. Local `.gzl` with `--dev` resolves & installs runtimes from Store `&channel=dev`, recording origin.json.
    ok(cli(&prefix, &origin, &["store", "install", local_app_path.to_str().unwrap(), "--dev"]));
    assert!(seen.lock().unwrap().iter().any(|s| s.path.contains("/api/v1/gizlets/github.com/gizlet/cli-runner/install") && s.path.contains("channel=dev")));
    assert!(prefix.join("device/packages/runtimes/io.gizlet.cli-runner/origin.json").is_file());
    assert!(prefix.join("device/packages/runtimes/io.gizlet.cli-engine/origin.json").is_file());

    // 3. Second local `.gzl` (no `--dev`) reuses already-installed dev runtime without querying stable!
    let before = seen.lock().unwrap().len();
    ok(cli(&prefix, &origin, &["install", local_b_path.to_str().unwrap()]));
    assert!(seen.lock().unwrap()[before..].iter().all(|s| !s.path.contains("/install")));

    // 4. `store updates` & `store upgrade` sees and upgrades installed runtime via its `origin.json`.
    let upd_list = ok(cli(&prefix, &origin, &["store", "updates"]));
    assert!(upd_list.contains("io.gizlet.cli-runner\t1.0.0-dev.1 -> 1.0.0-dev.2"), "{upd_list}");
    let req_body = seen.lock().unwrap().iter().rev().find(|s| s.path == "/api/v1/updates").unwrap().body.clone();
    assert!(req_body.contains("\"io.gizlet.cli-runner\"") && req_body.contains("\"dev\""));
    ok(cli(&prefix, &origin, &["store", "upgrade", "io.gizlet.cli-runner"]));

    // 5. `gizlet run` executes runner entry with `run --dir=... --entry=... --save=... -- <args>` and env vars.
    let run_out = ok(cli(&prefix, &origin, &["run", "dev.example.cli-app"]));
    assert!(run_out.contains("CMD:run --dir="), "{run_out}");
    assert!(run_out.contains("--entry=start.sh --save="), "{run_out}");
    assert!(run_out.contains("-- --fast --width=640"), "{run_out}");
    assert!(run_out.contains("APP_ID=dev.example.cli-app"), "{run_out}");
    assert!(run_out.contains("io.gizlet.cli-runner"), "{run_out}");
    assert!(run_out.contains("payload-"), "{run_out}");
    assert!(run_out.contains("\"mount_names\":[\"clie\"]"), "{run_out}");

    // 6. `gizlet remove` refuses while referenced; uninstalling both apps retains runtimes
    //    until explicit `Library::gc_runtimes()` removes the unreferenced pair.
    assert!(!cli(&prefix, &origin, &["remove", "io.gizlet.cli-runner"]).status.success());
    ok(cli(&prefix, &origin, &["uninstall", "dev.example.cli-app"]));
    assert!(prefix.join("device/packages/runtimes/io.gizlet.cli-runner").is_dir());
    ok(cli(&prefix, &origin, &["uninstall", "dev.example.cli-app-two"]));
    assert!(prefix.join("device/packages/runtimes/io.gizlet.cli-runner").is_dir());
    assert!(prefix.join("device/packages/runtimes/io.gizlet.cli-engine").is_dir());
    let mut removed = gizlet_launcher::apps::Library::new(prefix.clone()).gc_runtimes();
    removed.sort();
    assert_eq!(removed, vec!["io.gizlet.cli-engine", "io.gizlet.cli-runner"]);
    assert!(!prefix.join("device/packages/runtimes/io.gizlet.cli-runner").exists());
    assert!(!prefix.join("device/packages/runtimes/io.gizlet.cli-engine").exists());

    // 7. Wi-Fi `install_file_from` preserves its verified package while downloading missing runtimes.
    let _env_guard = ENV_LOCK.lock().unwrap();
    std::env::set_var("GIZLET_MIRROR", &origin);
    std::env::set_var("GIZLET_TIER", "lite");
    let library = gizlet_launcher::apps::Library::new(prefix.clone());
    let store = gizlet_launcher::store::Store::new(&library);
    let file_origin = gizlet_launcher::store::FileOrigin {
        repo: "github.com/gizlet/cli-app".into(),
        category: Some("game".into()),
        platform: None,
        tags: None,
        repository_id: Some(301),
        version: "1.0.0".into(),
        tag: Some("v1.0.0".into()),
        sha256: sha(&app_a_gzl),
        channel: Some("dev".into()),
        assets: None,
    };
    let installed_wifi = store.install_file_from(&library, &local_app_path, &file_origin);
    std::env::remove_var("GIZLET_MIRROR");
    std::env::remove_var("GIZLET_TIER");
    drop(_env_guard);
    let installed_wifi = installed_wifi.unwrap();
    assert_eq!(installed_wifi.id(), "dev.example.cli-app");
    assert!(library.find_runtime("io.gizlet.cli-runner").is_ok());
    assert!(library.find_runtime("io.gizlet.cli-engine").is_ok());
    assert_eq!(store.origin("dev.example.cli-app").unwrap().repo, "github.com/gizlet/cli-app");
}

#[test]
fn store_install_updates_tags_backfill_and_services_catalog_server_order() {
    let dir = TestDir(std::env::temp_dir().join(format!(
        "gizlet-store-tags-svc-{}",
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
    )));
    let prefix = dir.0.join("prefix");
    let target = gizlet_launcher::apps::device_target();

    let app_gzl = make_gzl(&[
        (
            "manifest.json",
            serde_json::json!({
                "schema": 1, "kind": "app", "id": "dev.example.taggame", "name": "Tag Game",
                "category": "game", "version": "1.0.0", "runtime": 1, "target": target, "tier": "lite",
                "entry": "bin/run"
            })
            .to_string()
            .as_bytes(),
            0o100644,
        ),
        ("bin/run", b"#!/bin/sh\nexit 0\n", 0o100755),
    ]);
    let updates_mode = Arc::new(Mutex::new("backfill"));
    let mode_for_srv = updates_mode.clone();
    let app_gzl_srv = app_gzl.clone();
    let target_srv = target.clone();
    let (origin, seen) = serve(move |req| {
        let pkg = |name: &str, bytes: &[u8]| {
            serde_json::json!({
                "file": name, "target": target_srv, "tier": "lite",
                "size": bytes.len(), "sha256": sha(bytes), "url": format!("https://gizlet.io/assets/{name}")
            })
        };
        match (req.method.as_str(), req.path.as_str()) {
            ("GET", p) if p.starts_with("/api/v1/resolve") => (
                200,
                serde_json::json!({ "repo": "github.com/gizlet/taggame" }).to_string().into_bytes(),
            ),
            ("GET", p) if p.starts_with("/api/v1/gizlets/github.com/gizlet/taggame/install") => (
                200,
                serde_json::json!({
                    "repo": "github.com/gizlet/taggame", "repository_id": 501,
                    "id": "dev.example.taggame", "name": "Tag Game",
                    "kind": "app", "category": "game", "platform": "native", "tags": ["action", "arcade"],
                    "version": "1.0.0", "tag": "v1.0.0",
                    "package": pkg("taggame.gzl", &app_gzl_srv)
                })
                .to_string()
                .into_bytes(),
            ),
            ("GET", "/assets/taggame.gzl") => (200, app_gzl_srv.clone()),
            ("POST", "/api/v1/updates") => {
                let parsed: serde_json::Value = serde_json::from_str(&req.body).unwrap();
                let mode = *mode_for_srv.lock().unwrap();
                let gizlets: Vec<_> = parsed["installed"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|one| match mode {
                        "backfill" => serde_json::json!({
                            "repo": one["repo"], "repository_id": 501, "id": one["id"],
                            "installed": one["version"], "status": "current", "version": one["version"],
                            "kind": "app", "category": "game", "platform": "portmaster", "tags": ["puzzle", "retro"]
                        }),
                        "omit" => serde_json::json!({
                            "repo": one["repo"], "repository_id": 501, "id": one["id"],
                            "installed": one["version"], "status": "current", "version": one["version"],
                            "kind": "app", "category": "game"
                        }),
                        _ => serde_json::json!({
                            "repo": one["repo"], "repository_id": 501, "id": one["id"],
                            "installed": one["version"], "status": "current", "version": one["version"],
                            "kind": "app", "category": "game", "platform": "portmaster", "tags": []
                        }),
                    })
                    .collect();
                (200, serde_json::json!({ "gizlets": gizlets }).to_string().into_bytes())
            }
            ("GET", p) if p.starts_with("/api/v1/gizlets?") && p.contains("kind=service") => (
                200,
                serde_json::json!({
                    "compat": p.split('&').find_map(|part| part.strip_prefix("compat=")),
                    "gizlets": [
                        { "repo": "github.com/gizlet/svc-b", "id": "dev.example.svcb", "name": "Svc B", "kind": "service", "fame": 50 },
                        { "repo": "github.com/gizlet/svc-a", "id": "dev.example.svca", "name": "Svc A", "kind": "service", "fame": 400 }
                    ],
                    "next_cursor": null
                })
                .to_string()
                .into_bytes(),
            ),
            _ => (404, serde_json::json!({"error":{"code":"not_found","message":"not found"}}).to_string().into_bytes()),
        }
    });

    // 1. Store install persists platform and tags returned by `/install` into `origins.json`.
    ok(cli(&prefix, &origin, &["store", "install", "github.com/gizlet/taggame"]));
    let library = gizlet_launcher::apps::Library::new(prefix.clone());
    let store = gizlet_launcher::store::Store::new(&library);
    assert_eq!(store.origin("dev.example.taggame").unwrap().platform.as_deref(), Some("native"));
    assert_eq!(store.origin("dev.example.taggame").unwrap().tags.as_deref(), Some(&["action".to_string(), "arcade".to_string()][..]));

    // 2. `/v1/updates` backfills updated platform and tags into `origins.json`.
    ok(cli(&prefix, &origin, &["store", "updates"]));
    assert_eq!(store.origin("dev.example.taggame").unwrap().platform.as_deref(), Some("portmaster"));
    assert_eq!(store.origin("dev.example.taggame").unwrap().tags.as_deref(), Some(&["puzzle".to_string(), "retro".to_string()][..]));

    // 3. An older mirror omitting `platform` and `tags` on `/v1/updates` must not erase saved metadata.
    *updates_mode.lock().unwrap() = "omit";
    ok(cli(&prefix, &origin, &["store", "updates"]));
    assert_eq!(store.origin("dev.example.taggame").unwrap().platform.as_deref(), Some("portmaster"));
    assert_eq!(store.origin("dev.example.taggame").unwrap().tags.as_deref(), Some(&["puzzle".to_string(), "retro".to_string()][..]));

    // 4. Explicit `"tags": []` on `/v1/updates` clears saved tags to `Some([])`.
    *updates_mode.lock().unwrap() = "clear";
    ok(cli(&prefix, &origin, &["store", "updates"]));
    assert_eq!(store.origin("dev.example.taggame").unwrap().tags, Some(Vec::new()));

    // 5. `list_services_catalog` queries `kind=service` (no category/platform) and keeps server rank even when Fame differs.
    let _env_guard = ENV_LOCK.lock().unwrap();
    std::env::set_var("GIZLET_MIRROR", &origin);
    let page = gizlet_launcher::store::Store::new(&library).list_services_catalog(None);
    std::env::remove_var("GIZLET_MIRROR");
    drop(_env_guard);
    let page = page.unwrap();
    let svc_req = seen.lock().unwrap().iter().find(|s| s.path.contains("kind=service")).unwrap().path.clone();
    assert!(!svc_req.contains("category="), "{svc_req}");
    assert!(!svc_req.contains("platform="), "{svc_req}");
    assert_eq!(page.gizlets.iter().map(|g| g.repo.as_str()).collect::<Vec<_>>(), ["github.com/gizlet/svc-b", "github.com/gizlet/svc-a"]);
}
