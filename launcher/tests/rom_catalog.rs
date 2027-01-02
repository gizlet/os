//! Integration tests of the ROM catalog:
//! - Per-platform sharded asset-rules sync (`/api/v1/asset-rules/summary` + `?platform=&generic=1`),
//!   candidate platform inference from L1 indices, zero-request no-op syncs, legacy `rom-rules.json`
//!   migration, and 404 fallback.
//! - Generic platform ROM auto-discovery (`generic = true`), manifest validation,
//!   exact-over-generic precedence, descriptor tie-breaking, deterministic synthetic IDs,
//!   and isolated per-ROM direct-launch shell provisioning + manual slot binding.

use gizlet_packages::apps::{self, AssetKind, DetectCheck, DetectRule, Library, Manifest, StringOrVec};
use gizlet_packages::local_assets::file_index::{IndexedFileEntry, VolumeFileIndex, FILE_INDEX_VERSION};
use gizlet_packages::local_assets::{self, BindingMode, MountedVolumes, ScanMode, VolumeInfo};
use gizlet_packages::rom_catalog::{
    self, build_rom_games, detect_candidate_platforms, list_rom_cards, load_rom_rules,
    match_mounted_volume_and_save, provision_direct_launch_shell, rom_rules_index_path,
    rom_rules_path, rom_rules_shard_path, sync_rom_rules_for_platforms, RomGameState, RomRuleEntry,
    RomRulesCache, DIRECT_LAUNCH_VERSION, ROM_RULES_SCHEMA,
};
use gizlet_packages::store::Store;
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;

static HTTP_TEST_LOCK: Mutex<()> = Mutex::new(());

struct MockApiGuard {
    stop: Arc<AtomicBool>,
    _lock: MutexGuard<'static, ()>,
}

impl Drop for MockApiGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        std::env::remove_var("GIZLET_MIRROR");
    }
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "gizlet-rom-catalog-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn spawn_mock_api(
    handler: impl Fn(&str) -> (u16, String) + Send + Sync + 'static,
) -> (String, String, Arc<Mutex<Vec<String>>>, MockApiGuard) {
    let lock = HTTP_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let origin = format!("http://{addr}");
    std::env::set_var("GIZLET_MIRROR", &origin);
    let requests = Arc::new(Mutex::new(Vec::new()));
    let req_bg = Arc::clone(&requests);
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    let handler = Arc::new(handler);

    thread::spawn(move || {
        while !stop_bg.load(Ordering::Acquire) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    // Accepted sockets inherit O_NONBLOCK on macOS/BSD; switch back
                    // to blocking mode so `read` honors the read timeout instead of
                    // returning WouldBlock immediately.
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                    let mut buf = [0u8; 8192];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|line| line.split_whitespace().nth(1))
                        .unwrap_or("/")
                        .to_string();
                    req_bg.lock().unwrap().push(path.clone());
                    let (status, body) = handler(&path);
                    let reason = match status {
                        200 => "OK",
                        304 => "Not Modified",
                        404 => "Not Found",
                        _ => "Error",
                    };
                    let resp = format!(
                        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });

    (
        origin,
        format!("http://{addr}/api"),
        requests,
        MockApiGuard { stop, _lock: lock },
    )
}

fn install_mock_runtime(prefix: &Path, id: &str, repo: &str) {
    let rt_dir = prefix.join("device/packages/runtimes").join(id);
    fs::create_dir_all(&rt_dir).unwrap();
    fs::write(rt_dir.join("rootfs.sqfs"), b"sqfs").unwrap();
    fs::write(
        rt_dir.join("manifest.json"),
        serde_json::json!({
            "schema": 3,
            "kind": "runtime",
            "runtime": 1,
            "id": id,
            "name": "Mock Runtime",
            "version": "1.0.0",
            "tier": "lite",
            "target": apps::device_target(),
            "rootfs": "rootfs.sqfs",
            "entry": "bin/run"
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        rt_dir.join("origin.json"),
        serde_json::json!({
            "repo": repo,
            "version": "1.0.0",
            "tag": "v1.0.0",
            "sha256": ""
        })
        .to_string(),
    )
    .unwrap();
}

#[test]
fn generic_manifest_validation_accepts_valid_and_rejects_invalid_descriptors() {
    let valid = serde_json::json!({
        "schema": 5,
        "kind": "app",
        "runtime": 1,
        "id": "io.gizlet.platform.nes",
        "name": "NES ROM Runner",
        "version": "0.1.0",
        "category": "game",
        "platform": "nes",
        "target": apps::device_target(),
        "tier": "lite",
        "runner": "github.com/gizlet/runtime-rag",
        "args": ["--core", "nestopia"],
        "entry": "rom/game.nes",
        "assets": [{
            "name": "rom",
            "kind": "file",
            "mount": "rom/game.nes",
            "download": false,
            "required": true,
            "generic": true,
            "detect": [{
                "extensions": [".nes", ".unf"],
                "dirs": ["nes", "fc"],
                "exclude": ["bios.nes", "bios/disksys.rom"],
                "checks": [{ "offset": 0, "equals": "NES\x1a" }]
            }]
        }]
    });
    let parsed = Manifest::parse(&valid.to_string()).expect("valid generic descriptor");
    assert!(parsed.is_generic_rom_descriptor());
    assert!(parsed.requires_local_assets());

    // Reject sha256 in generic rule.
    let mut bad_sha = valid.clone();
    bad_sha["assets"][0]["detect"][0]["sha256"] = serde_json::json!(["a".repeat(64)]);
    assert!(Manifest::parse(&bad_sha.to_string()).is_err());

    // Reject native platform.
    let mut bad_native = valid.clone();
    bad_native["platform"] = serde_json::json!("native");
    assert!(Manifest::parse(&bad_native.to_string()).is_err());

    // Reject missing runner.
    let mut bad_runner = valid.clone();
    bad_runner.as_object_mut().unwrap().remove("runner");
    assert!(Manifest::parse(&bad_runner.to_string()).is_err());

    // Reject dirs/exclude on non-generic file slot.
    let mut bad_non_generic = valid.clone();
    bad_non_generic["assets"][0]["generic"] = serde_json::json!(false);
    assert!(Manifest::parse(&bad_non_generic.to_string()).is_err());
}

#[test]
fn sharded_sync_fetches_only_candidate_platforms_skips_unchanged_and_handles_updates() {
    let base = temp_dir("sharded-sync");
    let nes_rev = Arc::new(Mutex::new(10u64));
    let nes_rev_srv = Arc::clone(&nes_rev);

    let (_origin, api_url, requests, stop) = spawn_mock_api(move |path| {
        if path == "/api/v1/platforms" {
            return (404, r#"{"error":{"code":"not_found"}}"#.into());
        }
        if path == "/api/v1/asset-rules/summary" {
            let nr = *nes_rev_srv.lock().unwrap();
            let body = serde_json::json!({
                "schema": 1,
                "epoch": 1,
                "latest_rev": nr.max(20),
                "platforms": [
                    { "platform": "gba", "rule_count": 1, "generic_count": 0, "latest_rev": 20 },
                    { "platform": "nes", "rule_count": 1, "generic_count": 1, "latest_rev": nr },
                    { "platform": "snes", "rule_count": 50, "generic_count": 1, "latest_rev": 15 }
                ]
            })
            .to_string();
            return (200, body);
        }
        if path.starts_with("/api/v1/asset-rules?") {
            assert!(
                path.contains("generic=1"),
                "sharded sync must request generic=1: {path}"
            );
            if path.contains("platform=nes") {
                let nr = *nes_rev_srv.lock().unwrap();
                if path.contains("since=10") && nr > 10 {
                    return (
                        200,
                        serde_json::json!({
                            "epoch": 1,
                            "rev": nr,
                            "latest_rev": nr,
                            "has_more": false,
                            "upserts": [{
                                "repo": "gizlet.io/idy/nes-zelda",
                                "id": "io.gizlet.nes.zelda",
                                "platform": "nes",
                                "name": "Zelda",
                                "names": {},
                                "runner": "github.com/gizlet/runtime-rag",
                                "args": ["--core", "nestopia"],
                                "entry": "rom/game.nes",
                                "can_direct_launch": true,
                                "asset": "rom",
                                "kind": "file",
                                "mount": "rom/game.nes",
                                "required": true,
                                "download": false,
                                "detect": [{ "extensions": [".nes"] }]
                            }],
                            "deletes": []
                        })
                        .to_string(),
                    );
                }
                return (
                    200,
                    serde_json::json!({
                        "epoch": 1,
                        "rev": nr,
                        "latest_rev": nr,
                        "has_more": false,
                        "upserts": [
                            {
                                "repo": "gizlet.io/idy/nes-contra",
                                "id": "io.gizlet.nes.contra",
                                "platform": "nes",
                                "name": "Contra",
                                "names": {},
                                "runner": "github.com/gizlet/runtime-rag",
                                "args": ["--core", "nestopia"],
                                "entry": "rom/game.nes",
                                "can_direct_launch": true,
                                "asset": "rom",
                                "kind": "file",
                                "mount": "rom/game.nes",
                                "required": true,
                                "download": false,
                                "detect": [{ "extensions": [".nes"] }]
                            },
                            {
                                "repo": "gizlet.io/idy/platform-nes",
                                "id": "io.gizlet.platform.nes",
                                "platform": "nes",
                                "name": "NES Runner",
                                "names": {},
                                "runner": "github.com/gizlet/runtime-rag",
                                "args": ["--core", "nestopia"],
                                "entry": "rom/game.nes",
                                "can_direct_launch": true,
                                "asset": "rom",
                                "kind": "file",
                                "mount": "rom/game.nes",
                                "required": true,
                                "download": false,
                                "generic": true,
                                "downloads": 50,
                                "fame": 20,
                                "detect": [{ "extensions": [".nes"], "dirs": ["nes"] }]
                            }
                        ],
                        "deletes": []
                    })
                    .to_string(),
                );
            }
            if path.contains("platform=gba") {
                return (
                    200,
                    serde_json::json!({
                        "epoch": 1,
                        "rev": 20,
                        "latest_rev": 20,
                        "has_more": false,
                        "upserts": [{
                            "repo": "gizlet.io/idy/gba-aria",
                            "id": "io.gizlet.gba.aria",
                            "platform": "gba",
                            "name": "Aria of Sorrow",
                            "names": {},
                            "runner": "github.com/gizlet/runtime-rag",
                            "args": ["--core", "mgba"],
                            "entry": "rom/game.gba",
                            "can_direct_launch": true,
                            "asset": "rom",
                            "kind": "file",
                            "mount": "rom/game.gba",
                            "required": true,
                            "download": false,
                            "detect": [{ "extensions": [".gba"] }]
                        }],
                        "deletes": []
                    })
                    .to_string(),
                );
            }
            panic!("unexpected platform sync request: {path}");
        }
        (404, "{}".into())
    });

    // Build an L1 index containing ONLY NES and GBA files (no SNES).
    let idx = VolumeFileIndex {
        version: FILE_INDEX_VERSION,
        volume_key: "uuid:CARD-1".into(),
        label: "TF2".into(),
        root: "/media/tf2".into(),
        scanned_roots: vec!["/media/tf2".into()],
        indexed_at: "2026-12-30T00:00:00Z".into(),
        scan_mode: ScanMode::Fast,
        dirs_count: 2,
        zips_count: 0,
        dirs: vec!["roms/nes".into(), "roms/gba".into()],
        files: vec![
            IndexedFileEntry { p: "roms/nes/homebrew.nes".into(), s: 1024, m: 0 },
            IndexedFileEntry { p: "roms/gba/aria.gba".into(), s: 2048, m: 0 },
        ],
    };
    let cands = detect_candidate_platforms(&base, &[&idx], &[]).expect("candidate set");
    assert!(cands.contains("nes"));
    assert!(cands.contains("gba"));
    assert!(!cands.contains("snes"));

    let library = Library::new(base.clone());
    let store = Store::with_api(&library, &api_url);

    // 1. Initial sharded sync fetches ONLY `gba` and `nes`, never `snes`.
    let (cache1, changed1) = sync_rom_rules_for_platforms(&base, &store, Some(&cands)).unwrap();
    assert!(changed1);
    assert!(rom_rules_index_path(&base).is_file());
    assert!(rom_rules_shard_path(&base, "nes").is_file());
    assert!(rom_rules_shard_path(&base, "gba").is_file());
    assert!(!rom_rules_shard_path(&base, "snes").is_file());
    assert_eq!(cache1.entries.len(), 3);
    assert_eq!(cache1.unique_game_count(), 2, "generic descriptor must not inflate unique_game_count");

    // 2. Re-sync when nothing changed makes ZERO diff requests.
    requests.lock().unwrap().clear();
    let (_, changed2) = sync_rom_rules_for_platforms(&base, &store, Some(&cands)).unwrap();
    assert!(!changed2);
    let reqs2 = requests.lock().unwrap().clone();
    assert!(reqs2.iter().any(|p| p == "/api/v1/asset-rules/summary"));
    assert!(!reqs2.iter().any(|p| p.starts_with("/api/v1/asset-rules?")), "unchanged shards must skip diff requests: {reqs2:?}");

    // 3. Bump ONLY `nes` rev to 25 -> fetches ONLY `platform=nes&since=10&generic=1`, never `gba`.
    *nes_rev.lock().unwrap() = 25;
    requests.lock().unwrap().clear();
    let (cache3, changed3) = sync_rom_rules_for_platforms(&base, &store, Some(&cands)).unwrap();
    assert!(changed3);
    let reqs3 = requests.lock().unwrap().clone();
    assert!(reqs3.iter().any(|p| p.contains("platform=nes") && p.contains("since=10") && p.contains("generic=1")));
    assert!(!reqs3.iter().any(|p| p.contains("platform=gba")), "unchanged gba shard must not be re-fetched: {reqs3:?}");
    assert_eq!(cache3.entries.len(), 4);
    assert!(load_rom_rules(&base).entries.iter().any(|e| e.id == "io.gizlet.nes.zelda"));

    drop(stop);
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn legacy_rom_rules_migrates_and_404_summary_falls_back_cleanly() {
    // 1. Legacy `rom-rules.json` at rev 10 (no generic) migrates and refreshes `nes` because server has generic_count=1.
    let base = temp_dir("legacy-migrate");
    let legacy_cache = RomRulesCache {
        schema: ROM_RULES_SCHEMA,
        epoch: 1,
        rev: 10,
        updated_at: "2026-12-28T00:00:00Z".into(),
        entries: vec![RomRuleEntry {
            repo: "gizlet.io/idy/nes-contra".into(),
            id: "io.gizlet.nes.contra".into(),
            platform: Some("nes".into()),
            name: "Contra".into(),
            names: BTreeMap::new(),
            tags: Vec::new(),
            color: None,
            device_icon_url: None,
            runner: None,
            runner_id: None,
            runtimes: Vec::new(),
            args: Vec::new(),
            entry: None,
            can_direct_launch: false,
            asset: "rom".into(),
            kind: AssetKind::File,
            mount: "rom/game.nes".into(),
            required: true,
            download: false,
            generic: false,
            downloads: 0,
            fame: 0,
            detect: vec![DetectRule { extensions: vec![".nes".into()], ..Default::default() }],
        }],
        shard_revs: BTreeMap::new(),
    };
    fs::create_dir_all(rom_rules_path(&base).parent().unwrap()).unwrap();
    fs::write(rom_rules_path(&base), serde_json::to_vec(&legacy_cache).unwrap()).unwrap();
    assert_eq!(load_rom_rules(&base).entries.len(), 1);

    let (_origin, api_url, requests, stop) = spawn_mock_api(|path| {
        if path == "/api/v1/asset-rules/summary" {
            return (
                200,
                serde_json::json!({
                    "schema": 1,
                    "epoch": 1,
                    "latest_rev": 10,
                    "platforms": [{ "platform": "nes", "rule_count": 1, "generic_count": 1, "latest_rev": 10 }]
                })
                .to_string(),
            );
        }
        if path.starts_with("/api/v1/asset-rules?") && path.contains("platform=nes") {
            assert!(path.contains("since=0"), "legacy migration with generic_count>0 must refresh since=0: {path}");
            return (
                200,
                serde_json::json!({
                    "epoch": 1,
                    "rev": 10,
                    "latest_rev": 10,
                    "has_more": false,
                    "upserts": [{
                        "repo": "gizlet.io/idy/platform-nes",
                        "id": "io.gizlet.platform.nes",
                        "platform": "nes",
                        "name": "NES Runner",
                        "names": {},
                        "runner": "github.com/gizlet/runtime-rag",
                        "args": ["--core", "nestopia"],
                        "entry": "rom/game.nes",
                        "can_direct_launch": true,
                        "asset": "rom",
                        "kind": "file",
                        "mount": "rom/game.nes",
                        "required": true,
                        "download": false,
                        "generic": true,
                        "detect": [{ "extensions": [".nes"] }]
                    }],
                    "deletes": []
                })
                .to_string(),
            );
        }
        (404, "{}".into())
    });

    let library = Library::new(base.clone());
    let store = Store::with_api(&library, &api_url);
    let (migrated, changed) = sync_rom_rules_for_platforms(&base, &store, None).unwrap();
    assert!(changed);
    assert!(rom_rules_index_path(&base).is_file());
    assert!(!rom_rules_path(&base).exists(), "legacy rom-rules.json should be replaced by sharded rom-rules/");
    assert!(migrated.entries.iter().any(|e| e.generic));
    assert!(requests.lock().unwrap().iter().any(|p| p.contains("platform=nes") && p.contains("since=0")));
    drop(stop);
    let _ = fs::remove_dir_all(&base);

    // 2. 404 on `/summary` falls back cleanly to legacy unscoped `/api/v1/asset-rules`.
    let base2 = temp_dir("fallback-404");
    let (_origin2, api_url2, requests2, stop2) = spawn_mock_api(|path| {
        if path == "/api/v1/asset-rules/summary" {
            return (404, r#"{"error":{"code":"not_found"}}"#.into());
        }
        if path.starts_with("/api/v1/asset-rules?") {
            return (
                200,
                serde_json::json!({
                    "epoch": 1,
                    "rev": 5,
                    "latest_rev": 5,
                    "has_more": false,
                    "upserts": [{
                        "repo": "gizlet.io/idy/nes-contra",
                        "id": "io.gizlet.nes.contra",
                        "platform": "nes",
                        "name": "Contra",
                        "names": {},
                        "asset": "rom",
                        "kind": "file",
                        "mount": "rom/game.nes",
                        "required": true,
                        "download": false,
                        "detect": [{ "extensions": [".nes"] }]
                    }],
                    "deletes": []
                })
                .to_string(),
            );
        }
        (404, "{}".into())
    });
    let lib2 = Library::new(base2.clone());
    let store2 = Store::with_api(&lib2, &api_url2);
    let (fb, fb_changed) = rom_catalog::sync_rom_rules_incremental(&base2, &store2).unwrap();
    assert!(fb_changed);
    assert_eq!(fb.entries.len(), 1);
    assert!(requests2.lock().unwrap().iter().any(|p| p.starts_with("/api/v1/asset-rules?since=0")));
    drop(stop2);
    let _ = fs::remove_dir_all(&base2);
}

#[test]
fn generic_discovery_precedence_exclusions_headers_and_isolated_per_rom_shell() {
    let base = temp_dir("generic-discover");
    let card = base.join("tf2");
    fs::create_dir_all(card.join("roms/nes")).unwrap();
    fs::create_dir_all(card.join("roms/other")).unwrap();

    // 1. Exact catalog game (`contra.nes`) -> must match exact rule ONLY (not duplicated as generic).
    let contra_bytes = b"NES\x1aCONTRA_EXACT_BYTES";
    fs::write(card.join("roms/nes/contra.nes"), contra_bytes).unwrap();
    // 2. Unmatched homebrew ROM with valid iNES header -> must be discovered by winning generic descriptor.
    fs::write(card.join("roms/nes/My_Homebrew_Game.nes"), b"NES\x1aHOMEBREW_DATA").unwrap();
    // 3. Excluded filename -> must be skipped by generic rule's `exclude`.
    fs::write(card.join("roms/nes/bios.nes"), b"NES\x1aBIOS_DATA").unwrap();
    // 4. Corrupt/non-iNES file -> must fail O(1) header check.
    fs::write(card.join("roms/nes/not_a_rom.nes"), b"BAD!NOT_INES_DATA").unwrap();
    // 5. File outside `dirs = ["nes", "fc"]` -> must be skipped by `dirs` constraint.
    fs::write(card.join("roms/other/stray.nes"), b"NES\x1aSTRAY_DATA").unwrap();

    let card_canon = fs::canonicalize(&card).unwrap();
    let vol = VolumeInfo {
        key: "uuid:GEN-TF2".into(),
        label: "TF2".into(),
        mount_root: card_canon.clone(),
    };
    let mounted = MountedVolumes::from_volumes(vec![vol.clone()]);
    let cancel = AtomicBool::new(false);
    local_assets::refresh_volume_file_index(
        &base,
        std::slice::from_ref(&vol),
        &mounted,
        None,
        ScanMode::Fast,
        &cancel,
        &mut |_| {},
    )
    .unwrap();

    install_mock_runtime(&base, "io.gizlet.runtime.rag", "github.com/gizlet/runtime-rag");

    let exact_contra = RomRuleEntry {
        repo: "gizlet.io/idy/nes-contra".into(),
        id: "io.gizlet.nes.contra".into(),
        platform: Some("nes".into()),
        name: "Contra".into(),
        names: BTreeMap::from([("zh-CN".into(), "魂斗罗".into())]),
        tags: vec!["action".into()],
        color: Some("#d9484d".into()),
        device_icon_url: None,
        runner: Some("github.com/gizlet/runtime-rag".into()),
        runner_id: None,
        runtimes: Vec::new(),
        args: vec!["--core".into(), "fceumm".into()],
        entry: Some("rom/game.nes".into()),
        can_direct_launch: true,
        asset: "rom".into(),
        kind: AssetKind::File,
        mount: "rom/game.nes".into(),
        required: true,
        download: false,
        generic: false,
        downloads: 0,
        fame: 0,
        detect: vec![DetectRule {
            extensions: vec![".nes".into()],
            checks: vec![DetectCheck {
                contains: Some(StringOrVec(vec!["CONTRA_EXACT_BYTES".into()])),
                ..Default::default()
            }],
            ..Default::default()
        }],
    };

    // Competing generic descriptors: `winner` has installed runner + higher fame than `loser`.
    let generic_loser = RomRuleEntry {
        repo: "gizlet.io/other/platform-nes-alt".into(),
        id: "io.gizlet.platform.nes.alt".into(),
        platform: Some("nes".into()),
        name: "Alt NES Runner".into(),
        names: BTreeMap::new(),
        tags: Vec::new(),
        color: None,
        device_icon_url: None,
        runner: Some("github.com/other/missing-emu".into()),
        runner_id: None,
        runtimes: Vec::new(),
        args: Vec::new(),
        entry: Some("rom/game.nes".into()),
        can_direct_launch: true,
        asset: "rom".into(),
        kind: AssetKind::File,
        mount: "rom/game.nes".into(),
        required: true,
        download: false,
        generic: true,
        downloads: 500,
        fame: 999,
        detect: vec![DetectRule {
            extensions: vec![".nes".into()],
            ..Default::default()
        }],
    };
    let generic_winner = RomRuleEntry {
        repo: "gizlet.io/idy/platform-nes".into(),
        id: "io.gizlet.platform.nes".into(),
        platform: Some("nes".into()),
        name: "NES ROM Runner".into(),
        names: BTreeMap::new(),
        tags: Vec::new(),
        color: Some("#d9484d".into()),
        device_icon_url: None,
        runner: Some("github.com/gizlet/runtime-rag".into()),
        runner_id: None,
        runtimes: Vec::new(),
        args: vec!["--core".into(), "nestopia".into()],
        entry: Some("rom/game.nes".into()),
        can_direct_launch: true,
        asset: "rom".into(),
        kind: AssetKind::File,
        mount: "rom/game.nes".into(),
        required: true,
        download: false,
        generic: true,
        downloads: 100,
        fame: 50,
        detect: vec![DetectRule {
            extensions: vec![".nes".into()],
            dirs: vec!["nes".into(), "fc".into()],
            exclude: vec!["bios.nes".into()],
            checks: vec![DetectCheck {
                offset: Some(0),
                equals: Some(StringOrVec(vec!["NES\x1a".into()])),
                ..Default::default()
            }],
            ..Default::default()
        }],
    };

    let rules = RomRulesCache {
        schema: ROM_RULES_SCHEMA,
        epoch: 1,
        rev: 12,
        updated_at: "2026-12-30T00:00:00Z".into(),
        entries: vec![exact_contra, generic_loser, generic_winner],
        shard_revs: BTreeMap::from([("nes".into(), 12)]),
    };

    let mc = match_mounted_volume_and_save(&base, &rules, &vol, ScanMode::Fast, &cancel)
        .unwrap()
        .expect("match cache");
    assert_eq!(mc.results.len(), 1, "only exact Contra should be in exact results");
    assert!(mc.generic_complete, "new caches retain all generic matches for zero-IO collision spillover");
    let gm = mc
        .generic_matches
        .iter()
        .find(|m| m.display_path.ends_with("My_Homebrew_Game.nes"))
        .expect("My_Homebrew_Game.nes must be present in generic_matches");
    assert_eq!(gm.title, "My Homebrew Game");
    assert_eq!(gm.descriptor_repo, "gizlet.io/idy/platform-nes", "installed runner descriptor must win");
    assert!(gm.synthetic_id.starts_with("io.gizlet.rom.nes."));
    assert!(gizlet_base::names::is_valid_id(&gm.synthetic_id));

    let library = Library::new(base.clone());
    let store = Store::new(&library);
    let (cards, caches) = list_rom_cards(&base, &mounted);
    let rows = build_rom_games(&rules, &cards, &caches, None, &[], &library, &HashSet::new(), "zh-CN");
    assert_eq!(rows.len(), 2, "Contra + My Homebrew Game");

    let hb = rows
        .iter()
        .find(|r| r.id == gm.synthetic_id)
        .expect("generic homebrew row");
    assert_eq!(hb.state, RomGameState::ReadyDirectLaunch);
    assert!(hb.generic_source.is_some());
    assert!(hb.repo.is_empty(), "generic ROM row must keep empty repo");

    // Provision isolated per-ROM direct-launch shell and verify manifest + origin + exact Manual binding.
    let provisioned_id =
        provision_direct_launch_shell(&base, &library, &store, hb, None, &mounted)
            .expect("provision generic ROM shell");
    assert_eq!(provisioned_id, gm.synthetic_id);

    let scanned = library.scan();
    let pkg = scanned
        .iter()
        .find(|a| a.id() == gm.synthetic_id)
        .expect("provisioned generic ROM loaded by library");
    assert_eq!(pkg.manifest.version, DIRECT_LAUNCH_VERSION);
    assert!(!pkg.manifest.is_generic_rom_descriptor(), "per-ROM shell must not be generic");
    assert_eq!(store.origin(&gm.synthetic_id).map(|o| o.repo), Some(String::new()));

    let bindings = local_assets::load_bindings(&base);
    let slot = bindings
        .apps
        .get(&gm.synthetic_id)
        .and_then(|m| m.get("rom"))
        .expect("generic ROM slot binding saved");
    assert_eq!(slot.mode, BindingMode::Manual);
    assert!(slot.path.ends_with("roms/nes/My_Homebrew_Game.nes"));
    assert!(local_assets::check_launch_readiness(&library, pkg, &mounted).is_ok());

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn codex_regressions_dir_ports_stable_ids_can_direct_launch_and_partial_404_fallback() {
    // 1. Directory-based port (`games/Undertale/data.win`) keeps `port` eligible in candidate set.
    let base = temp_dir("codex-regressions");
    let port_idx = VolumeFileIndex {
        version: FILE_INDEX_VERSION,
        volume_key: "uuid:PORT-1".into(),
        label: "TF2".into(),
        root: "/media/tf2".into(),
        scanned_roots: vec!["/media/tf2".into()],
        indexed_at: "2026-12-30T00:00:00Z".into(),
        scan_mode: ScanMode::Fast,
        dirs_count: 2,
        zips_count: 0,
        dirs: vec!["games".into(), "games/Undertale".into()],
        files: vec![IndexedFileEntry {
            p: "games/Undertale/data.win".into(),
            s: 0,
            m: 0,
        }],
    };
    let cands = detect_candidate_platforms(&base, &[&port_idx], &[]).expect("candidate set");
    assert!(cands.contains("port"), "directory-based port must stay eligible: {cands:?}");
    assert!(!cands.contains("snes"), "unrelated console shard should still be skipped");

    // 2. Two same-named generic ROMs in different folders keep completely stable IDs when one disappears.
    let card = base.join("card");
    fs::create_dir_all(card.join("roms/nes/a")).unwrap();
    fs::create_dir_all(card.join("roms/nes/b")).unwrap();
    fs::write(card.join("roms/nes/a/game.nes"), b"NES\x1aROM_A").unwrap();
    fs::write(card.join("roms/nes/b/game.nes"), b"NES\x1aROM_B").unwrap();
    let card_canon = fs::canonicalize(&card).unwrap();
    let vol = VolumeInfo {
        key: "uuid:STABLE-ID".into(),
        label: "TF2".into(),
        mount_root: card_canon.clone(),
    };
    let mounted = MountedVolumes::from_volumes(vec![vol.clone()]);
    let cancel = AtomicBool::new(false);
    local_assets::refresh_volume_file_index(
        &base,
        std::slice::from_ref(&vol),
        &mounted,
        None,
        ScanMode::Fast,
        &cancel,
        &mut |_| {},
    )
    .unwrap();

    // Non-direct-launch generic descriptor (`can_direct_launch = false`, e.g. extra required BIOS)
    // must be ignored in favor of a valid direct-launch descriptor (or skipped when alone).
    let bad_generic = RomRuleEntry {
        repo: "gizlet.io/idy/platform-nes-needs-bios".into(),
        id: "io.gizlet.platform.nes.bios".into(),
        platform: Some("nes".into()),
        name: "NES With Required BIOS".into(),
        names: BTreeMap::new(),
        tags: Vec::new(),
        color: None,
        device_icon_url: None,
        runner: Some("github.com/gizlet/runtime-rag".into()),
        runner_id: None,
        runtimes: Vec::new(),
        args: Vec::new(),
        entry: Some("rom/game.nes".into()),
        can_direct_launch: false,
        asset: "rom".into(),
        kind: AssetKind::File,
        mount: "rom/game.nes".into(),
        required: true,
        download: false,
        generic: true,
        downloads: 9999,
        fame: 9999,
        detect: vec![DetectRule {
            extensions: vec![".nes".into()],
            dirs: vec!["nes".into()],
            ..Default::default()
        }],
    };
    let good_generic = RomRuleEntry {
        repo: "gizlet.io/idy/platform-nes".into(),
        id: "io.gizlet.platform.nes".into(),
        platform: Some("nes".into()),
        name: "NES Runner".into(),
        names: BTreeMap::new(),
        tags: Vec::new(),
        color: None,
        device_icon_url: None,
        runner: Some("github.com/gizlet/runtime-rag".into()),
        runner_id: None,
        runtimes: Vec::new(),
        args: Vec::new(),
        entry: Some("rom/game.nes".into()),
        can_direct_launch: true,
        asset: "rom".into(),
        kind: AssetKind::File,
        mount: "rom/game.nes".into(),
        required: true,
        download: false,
        generic: true,
        downloads: 10,
        fame: 5,
        detect: vec![DetectRule {
            extensions: vec![".nes".into()],
            dirs: vec!["nes".into()],
            ..Default::default()
        }],
    };

    // Alone, `can_direct_launch = false` produces 0 generic matches.
    let only_bad = RomRulesCache {
        schema: ROM_RULES_SCHEMA,
        epoch: 1,
        rev: 1,
        updated_at: String::new(),
        entries: vec![bad_generic.clone()],
        shard_revs: BTreeMap::from([("nes".into(), 1)]),
    };
    let mc_bad = match_mounted_volume_and_save(&base, &only_bad, &vol, ScanMode::Fast, &cancel)
        .unwrap()
        .unwrap();
    assert!(mc_bad.generic_matches.is_empty());

    // With both present, `good_generic` wins and both `a/game.nes` and `b/game.nes` get distinct IDs.
    let rules = RomRulesCache {
        schema: ROM_RULES_SCHEMA,
        epoch: 1,
        rev: 2,
        updated_at: String::new(),
        entries: vec![bad_generic, good_generic],
        shard_revs: BTreeMap::from([("nes".into(), 2)]),
    };
    let mc1 = match_mounted_volume_and_save(&base, &rules, &vol, ScanMode::Fast, &cancel)
        .unwrap()
        .unwrap();
    assert_eq!(mc1.generic_matches.len(), 2);
    let id_a = mc1
        .generic_matches
        .iter()
        .find(|m| m.display_path.ends_with("a/game.nes"))
        .unwrap()
        .synthetic_id
        .clone();
    let id_b_before = mc1
        .generic_matches
        .iter()
        .find(|m| m.display_path.ends_with("b/game.nes"))
        .unwrap()
        .synthetic_id
        .clone();
    assert_ne!(id_a, id_b_before);

    // Delete `a/game.nes` and rescan: `b/game.nes` MUST keep the exact same synthetic_id!
    fs::remove_file(card.join("roms/nes/a/game.nes")).unwrap();
    local_assets::refresh_volume_file_index(
        &base,
        std::slice::from_ref(&vol),
        &mounted,
        None,
        ScanMode::Fast,
        &cancel,
        &mut |_| {},
    )
    .unwrap();
    let mc2 = match_mounted_volume_and_save(&base, &rules, &vol, ScanMode::Fast, &cancel)
        .unwrap()
        .unwrap();
    assert_eq!(mc2.generic_matches.len(), 1);
    assert_eq!(mc2.generic_matches[0].synthetic_id, id_b_before);

    // A second TF card with the same relative path (`roms/nes/b/game.nes`) MUST receive a
    // distinct synthetic ID so swapping cards never binds to the wrong card's shell or saves.
    let card2 = base.join("card2");
    fs::create_dir_all(card2.join("roms/nes/b")).unwrap();
    fs::write(card2.join("roms/nes/b/game.nes"), b"NES\x1aROM_B_CARD2").unwrap();
    let card2_canon = fs::canonicalize(&card2).unwrap();
    let vol2 = VolumeInfo {
        key: "uuid:STABLE-ID-2".into(),
        label: "TF2".into(),
        mount_root: card2_canon,
    };
    let mounted2 = MountedVolumes::from_volumes(vec![vol2.clone()]);
    local_assets::refresh_volume_file_index(
        &base,
        std::slice::from_ref(&vol2),
        &mounted2,
        None,
        ScanMode::Fast,
        &cancel,
        &mut |_| {},
    )
    .unwrap();
    let mc_card2 = match_mounted_volume_and_save(&base, &rules, &vol2, ScanMode::Fast, &cancel)
        .unwrap()
        .unwrap();
    assert_eq!(mc_card2.generic_matches.len(), 1);
    assert_ne!(
        mc_card2.generic_matches[0].synthetic_id, id_b_before,
        "different cards with the same relative path must get distinct synthetic IDs"
    );

    // 3. Partial shard sync followed by 404 `/summary` fallback MUST request `since=0` so
    // previously unfetched platforms at older revisions are not skipped.
    let base_fb = temp_dir("partial-404-fallback");
    let mode = Arc::new(Mutex::new("summary"));
    let mode_h = Arc::clone(&mode);
    let fallback_since = Arc::new(Mutex::new(Vec::<String>::new()));
    let fb_h = Arc::clone(&fallback_since);
    let (_origin, api_url, _requests, stop) = spawn_mock_api(move |path| {
        let cur = *mode_h.lock().unwrap();
        if path == "/api/v1/platforms" {
            return (404, "{}".into());
        }
        if path == "/api/v1/asset-rules/summary" {
            if cur == "summary" {
                return (
                    200,
                    serde_json::json!({
                        "schema": 1,
                        "epoch": 1,
                        "latest_rev": 50,
                        "platforms": [
                            { "platform": "nes", "rule_count": 1, "generic_count": 0, "latest_rev": 50 },
                            { "platform": "gba", "rule_count": 1, "generic_count": 0, "latest_rev": 20 }
                        ]
                    })
                    .to_string(),
                );
            }
            return (404, "{}".into());
        }
        if path.starts_with("/api/v1/asset-rules?") {
            if cur == "legacy" {
                fb_h.lock().unwrap().push(path.to_string());
                return (
                    200,
                    serde_json::json!({
                        "epoch": 1,
                        "rev": 50,
                        "latest_rev": 50,
                        "has_more": false,
                        "upserts": [
                            {
                                "repo": "gizlet.io/idy/nes-1",
                                "id": "io.gizlet.nes.one",
                                "platform": "nes",
                                "name": "NES 1",
                                "names": {},
                                "asset": "rom",
                                "kind": "file",
                                "mount": "rom/game.nes",
                                "required": true,
                                "download": false,
                                "detect": [{ "extensions": [".nes"] }]
                            },
                            {
                                "repo": "gizlet.io/idy/gba-1",
                                "id": "io.gizlet.gba.one",
                                "platform": "gba",
                                "name": "GBA 1",
                                "names": {},
                                "asset": "rom",
                                "kind": "file",
                                "mount": "rom/game.gba",
                                "required": true,
                                "download": false,
                                "detect": [{ "extensions": [".gba"] }]
                            }
                        ],
                        "deletes": []
                    })
                    .to_string(),
                );
            }
            if path.contains("platform=nes") {
                return (
                    200,
                    serde_json::json!({
                        "epoch": 1,
                        "rev": 50,
                        "latest_rev": 50,
                        "has_more": false,
                        "upserts": [{
                            "repo": "gizlet.io/idy/nes-1",
                            "id": "io.gizlet.nes.one",
                            "platform": "nes",
                            "name": "NES 1",
                            "names": {},
                            "asset": "rom",
                            "kind": "file",
                            "mount": "rom/game.nes",
                            "required": true,
                            "download": false,
                            "detect": [{ "extensions": [".nes"] }]
                        }],
                        "deletes": []
                    })
                    .to_string(),
                );
            }
        }
        (404, "{}".into())
    });

    let lib_fb = Library::new(base_fb.clone());
    let store_fb = Store::with_api(&lib_fb, &api_url);
    let only_nes = std::collections::BTreeSet::from(["nes".to_string()]);
    let (partial, _) = sync_rom_rules_for_platforms(&base_fb, &store_fb, Some(&only_nes)).unwrap();
    assert_eq!(partial.rev, 50);
    assert_eq!(partial.entries.len(), 1);

    // Switch to legacy 404 mirror: fallback MUST request `since=0` and pull in `gba` (rev 20).
    *mode.lock().unwrap() = "legacy";
    let (full, _) = sync_rom_rules_for_platforms(&base_fb, &store_fb, Some(&only_nes)).unwrap();
    let reqs = fallback_since.lock().unwrap().clone();
    assert!(
        reqs.iter().any(|p| p.contains("since=0")),
        "fallback from partial shard cache must use since=0, got: {reqs:?}"
    );
    assert!(full.entries.iter().any(|e| e.id == "io.gizlet.gba.one"));

    drop(stop);
    let _ = fs::remove_dir_all(&base);
    let _ = fs::remove_dir_all(&base_fb);
}

#[test]
fn builtin_generic_seed_discovers_roms_offline_and_yields_to_cloud_descriptors() {
    let builtin = rom_catalog::builtin_generic_descriptors();
    assert_eq!(builtin.len(), 32, "compiled-in offline seed must cover all 32 retro platforms");
    let mut seen_plats = std::collections::BTreeSet::new();
    for entry in builtin {
        assert!(entry.generic, "{} must set generic = true", entry.id);
        assert!(entry.can_direct_launch, "{} must allow direct launch", entry.id);
        assert!(gizlet_base::names::is_valid_id(&entry.id), "invalid id {}", entry.id);
        assert!(!entry.detect.is_empty(), "{} must declare detect rules", entry.id);
        assert!(entry.runner.as_deref().is_some_and(|r| !r.is_empty()));
        assert_eq!(entry.entry.as_deref(), Some(entry.mount.as_str()));
        let plat = entry.platform.as_deref().expect("platform").to_string();
        assert!(seen_plats.insert(plat.clone()), "duplicate builtin platform {plat}");
    }

    let base = temp_dir("builtin-generic-offline");
    let card = base.join("tf2");
    fs::create_dir_all(card.join("roms/nes")).unwrap();
    fs::create_dir_all(card.join("roms/gba")).unwrap();
    fs::create_dir_all(card.join("roms/fbneo")).unwrap();
    fs::create_dir_all(card.join("roms/psp")).unwrap();

    fs::write(card.join("roms/nes/Super_Demo.nes"), b"NES\x1aDEMO_ROM").unwrap();
    fs::write(card.join("roms/fbneo/sfiii3.zip"), b"PK\x03\x04FAKE_ARCADE_ZIP").unwrap();
    fs::write(card.join("roms/fbneo/neogeo.zip"), b"PK\x03\x04BIOS_EXCLUDED").unwrap();
    fs::write(card.join("roms/psp/CrisisCore.iso"), b"PSP_ISO_DATA").unwrap();
        // Chinese-named single-ROM GBA archive (matching real TF2 packs).
    {
        let zip_path = card.join("roms/gba/[汉化]口袋妖怪.zip");
        let f = fs::File::create(&zip_path).unwrap();
        let mut zw = gizlet_packages::zip::ZipWriter::new(f);
        let payload = b"GBA_ROM_BYTES";
        zw.add_file(
            "Pokemon_CN.gba",
            std::time::SystemTime::UNIX_EPOCH,
            payload.len() as u64,
            &mut &payload[..],
            &mut |_| {},
        )
        .unwrap();
        zw.finish().unwrap();
    }

    let card_canon = fs::canonicalize(&card).unwrap();
    let vol = VolumeInfo {
        key: "uuid:OFFLINE-TF2".into(),
        label: "TF2".into(),
        mount_root: card_canon,
    };
    let mounted = MountedVolumes::from_volumes(vec![vol.clone()]);
    let cancel = AtomicBool::new(false);
    local_assets::refresh_volume_file_index(
        &base,
        std::slice::from_ref(&vol),
        &mounted,
        None,
        ScanMode::Fast,
        &cancel,
        &mut |_| {},
    )
    .unwrap();

    // Only runtime-rag is installed offline (runtime-fbneo and runtime-ppsspp are not).
    install_mock_runtime(&base, "io.gizlet.runtime-rag", "github.com/gizlet/runtime-rag");

    // 1. Fresh offline card with empty `RomRulesCache::default()` must discover all 4 ROMs
    //    (and exclude `neogeo.zip` BIOS).
    let empty_rules = RomRulesCache::default();
    let mc = match_mounted_volume_and_save(&base, &empty_rules, &vol, ScanMode::Fast, &cancel)
        .unwrap()
        .expect("offline match cache");
    assert!(mc.results.is_empty());
    assert_eq!(mc.generic_matches.len(), 4, "expected nes, gba zip, fbneo, psp: {:?}", mc.generic_matches);
    assert!(!mc.generic_matches.iter().any(|m| m.display_path.ends_with("neogeo.zip")));

    let lib = Library::new(base.clone());
    let store = Store::new(&lib);
    let (cards, caches) = list_rom_cards(&base, &mounted);
    let games = build_rom_games(
        &empty_rules,
        &cards,
        &caches,
        None,
        &[],
        &lib,
        &HashSet::new(),
        "zh-CN",
    );
    assert_eq!(games.len(), 4, "offline build_rom_games must emit all 4 generic ROM rows");
    let nes_row = games.iter().find(|g| g.platform.as_deref() == Some("nes")).expect("nes row");
    assert_eq!(nes_row.state, RomGameState::ReadyDirectLaunch, "installed runtime-rag must be offline direct-launchable");
    let gba_row = games.iter().find(|g| g.platform.as_deref() == Some("gba")).expect("gba zip row");
    assert_eq!(gba_row.state, RomGameState::ReadyDirectLaunch);
    assert_eq!(
        gba_row.name, "[汉化]口袋妖怪",
        "single-ROM .zip title must use the outer archive stem instead of inner Pokemon_CN.gba"
    );
    let fbneo_row = games.iter().find(|g| g.platform.as_deref() == Some("fbneo")).expect("fbneo row");
    assert_eq!(fbneo_row.state, RomGameState::NeedPrepare, "missing runtime-fbneo must surface NeedPrepare");
    assert_eq!(
        fbneo_row.generic_source.as_ref().map(|s| s.descriptor_repo.as_str()),
        Some("gizlet.io/idy/rom-fbneo")
    );

    // Offline direct-launch shell provisioning must succeed for the built-in NES descriptor.
    let shell_id = provision_direct_launch_shell(&base, &lib, &store, nes_row, None, &mounted)
        .expect("offline direct-launch shell");
    assert_eq!(shell_id, nes_row.id);

    // 2. Cloud-synced generic descriptor from a DIFFERENT repository must strictly override
    //    even an UNPLUGGED card's cached built-in match without rescanning the card, while
    //    unsynced platforms keep falling back to their built-in seed, and a cloud revocation
    //    (`can_direct_launch = false`) suppresses the stale built-in match.
    let cloud_nes_alt = RomRuleEntry {
        repo: "gizlet.io/community/nes-alt".into(),
        id: "io.gizlet.community.nes".into(),
        platform: Some("nes".into()),
        name: "NES Cloud Alt".into(),
        names: BTreeMap::new(),
        tags: vec!["arcade".into()],
        color: Some("#d9484d".into()),
        device_icon_url: Some("https://gizlet.io/assets/gizlet.io/community/nes-alt/v0.1.0/~device/icon.png".into()),
        runner: Some("github.com/gizlet/runtime-rag".into()),
        runner_id: None,
        runtimes: Vec::new(),
        args: vec!["--core".into(), "fceumm".into()],
        entry: Some("rom/game.nes".into()),
        can_direct_launch: true,
        asset: "rom".into(),
        kind: AssetKind::File,
        mount: "rom/game.nes".into(),
        required: true,
        download: false,
        generic: true,
        downloads: 10,
        fame: 50,
        detect: vec![DetectRule {
            extensions: vec![".nes".into()],
            ..Default::default()
        }],
    };
    let cloud_psp_revoked = RomRuleEntry {
        repo: "gizlet.io/idy/rom-psp".into(),
        id: "io.gizlet.platform.psp".into(),
        platform: Some("psp".into()),
        name: "PSP Revoked".into(),
        names: BTreeMap::new(),
        tags: Vec::new(),
        color: None,
        device_icon_url: None,
        runner: Some("github.com/gizlet/runtime-ppsspp".into()),
        runner_id: None,
        runtimes: Vec::new(),
        args: Vec::new(),
        entry: Some("rom/game.iso".into()),
        can_direct_launch: false,
        asset: "rom".into(),
        kind: AssetKind::File,
        mount: "rom/game.iso".into(),
        required: true,
        download: false,
        generic: true,
        downloads: 1,
        fame: 1,
        detect: vec![DetectRule {
            extensions: vec![".iso".into()],
            ..Default::default()
        }],
    };
    let synced_rules = RomRulesCache {
        schema: ROM_RULES_SCHEMA,
        epoch: 1,
        rev: 9000,
        updated_at: "2026-12-31T00:00:00Z".into(),
        entries: vec![cloud_nes_alt, cloud_psp_revoked],
        shard_revs: BTreeMap::from([("nes".into(), 9000), ("psp".into(), 9000)]),
    };
    // Simulate an unplugged card (`MountedVolumes::from_volumes(vec![])`): cached offline
    // built-in matches MUST resolve to the new cloud repo for `nes`, suppress revoked `psp`,
    // and retain built-in fallback for unsynced `fbneo`.
    let unplugged = MountedVolumes::from_volumes(Vec::new());
    let (cards_unplugged, caches_unplugged) = list_rom_cards(&base, &unplugged);
    let games_unplugged = build_rom_games(
        &synced_rules,
        &cards_unplugged,
        &caches_unplugged,
        None,
        &[],
        &lib,
        &HashSet::new(),
        "zh-CN",
    );
    let nes_unplugged = games_unplugged
        .iter()
        .find(|g| g.platform.as_deref() == Some("nes"))
        .expect("unplugged nes row overridden by different cloud repo");
    assert_eq!(nes_unplugged.args, vec!["--core", "fceumm"]);
    assert_eq!(
        nes_unplugged.generic_source.as_ref().map(|s| s.descriptor_repo.as_str()),
        Some("gizlet.io/community/nes-alt")
    );
    assert!(
        !games_unplugged.iter().any(|g| g.platform.as_deref() == Some("psp")),
        "cloud can_direct_launch=false revocation must suppress stale builtin match"
    );
    assert!(
        games_unplugged.iter().any(|g| g.platform.as_deref() == Some("fbneo")),
        "unsynced platforms keep builtin fallback on unplugged card"
    );

    // Also verify online rescan with synced cloud rules.
    let _mc2 = match_mounted_volume_and_save(&base, &synced_rules, &vol, ScanMode::Fast, &cancel)
        .unwrap()
        .expect("synced match cache");
    let (cards2, caches2) = list_rom_cards(&base, &mounted);
    let games2 = build_rom_games(
        &synced_rules,
        &cards2,
        &caches2,
        None,
        &[],
        &lib,
        &HashSet::new(),
        "zh-CN",
    );
    let nes_cloud = games2.iter().find(|g| g.platform.as_deref() == Some("nes")).expect("nes cloud row");
    assert_eq!(nes_cloud.args, vec!["--core", "fceumm"], "cloud generic descriptor must override builtin args");
    assert_eq!(nes_cloud.tags, vec!["arcade"], "cloud generic descriptor must override builtin tags");
    assert!(
        nes_cloud.slots[0].device_icon_url.is_some(),
        "cloud generic descriptor must override builtin slot metadata"
    );
    assert!(games2.iter().any(|g| g.platform.as_deref() == Some("fbneo")), "unsynced platforms keep builtin fallback");
    assert!(
        !builtin.iter().flat_map(|e| &e.detect).flat_map(|d| &d.extensions).any(|ext| matches!(ext.as_str(), ".cue" | ".ccd" | ".gdi" | ".m3u")),
        "single-file builtin descriptors must exclude multi-file disc sheets"
    );

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn generic_direct_launch_preserves_multi_ext_and_arcade_romset_stems() {
    let base = temp_dir("generic-multi-ext-arcade");
    let card = base.join("tf2");
    for dir in [
        "Roms/PS",
        "Roms/psp",
        "Roms/dc",
        "Roms/pcecd",
        "Roms/nes",
        "Roms/pico8",
        "Roms/fbneo",
        "Roms/naomi",
    ] {
        fs::create_dir_all(card.join(dir)).unwrap();
    }

    // Real-world multi-extension & arcade ROM files across platforms:
    fs::write(card.join("Roms/PS/放浪冒险谭.PBP"), b"\x00PBPFAKE_PSX_EBOOT").unwrap();
    fs::write(card.join("Roms/psp/CrisisCore.ISO"), b"FAKE_PSP_ISO_DATA").unwrap();
    fs::write(card.join("Roms/dc/Sonic.CDI"), b"FAKE_DC_CDI_DATA").unwrap();
    fs::write(card.join("Roms/pcecd/DraculaX.CHD"), b"MComprHD_PCECD").unwrap();
    fs::write(card.join("Roms/nes/Zelda.FDS"), b"FDS\x1aFAKE_DISK").unwrap();
    fs::write(card.join("Roms/pico8/celeste.p8"), b"pico-8 cartridge // http://www.pico-8.com\n").unwrap();
    fs::write(card.join("Roms/fbneo/SFIII3.ZIP"), b"PK\x03\x04FAKE_CPS3").unwrap();
    fs::write(card.join("Roms/fbneo/kof97.7z"), b"7z\xbc\xaf\x27\x1cFAKE_7Z").unwrap();
    fs::write(card.join("Roms/naomi/mvsc2.zip"), b"PK\x03\x04FAKE_NAOMI").unwrap();

    // Zipped compound `.p8.png` cartridge to verify double-extension retention through rom-cache.
    {
        let zip_path = card.join("Roms/pico8/packed.zip");
        let f = fs::File::create(&zip_path).unwrap();
        let mut zw = gizlet_packages::zip::ZipWriter::new(f);
        let payload = b"\x89PNG\r\n\x1a\nFAKE_P8_PNG";
        zw.add_file(
            "Jelpi.P8.PNG",
            std::time::SystemTime::UNIX_EPOCH,
            payload.len() as u64,
            &mut &payload[..],
            &mut |_| {},
        )
        .unwrap();
        zw.finish().unwrap();
    }

    let card_canon = fs::canonicalize(&card).unwrap();
    let vol = VolumeInfo {
        key: "uuid:MULTI-EXT-TF2".into(),
        label: "GIZLETDATA".into(),
        mount_root: card_canon,
    };
    let mounted = MountedVolumes::from_volumes(vec![vol.clone()]);
    let cancel = AtomicBool::new(false);
    local_assets::refresh_volume_file_index(
        &base,
        std::slice::from_ref(&vol),
        &mounted,
        None,
        ScanMode::Fast,
        &cancel,
        &mut |_| {},
    )
    .unwrap();

    for (rt_id, rt_repo) in [
        ("io.gizlet.runtime-psx", "github.com/gizlet/runtime-psx"),
        ("io.gizlet.runtime-ppsspp", "github.com/gizlet/runtime-ppsspp"),
        ("io.gizlet.runtime-flycast", "github.com/gizlet/runtime-flycast"),
        ("io.gizlet.runtime-rag", "github.com/gizlet/runtime-rag"),
        ("io.gizlet.runtime-fbneo", "github.com/gizlet/runtime-fbneo"),
    ] {
        install_mock_runtime(&base, rt_id, rt_repo);
    }

    let empty_rules = RomRulesCache::default();
    let mc = match_mounted_volume_and_save(&base, &empty_rules, &vol, ScanMode::Fast, &cancel)
        .unwrap()
        .expect("offline match cache");
    assert_eq!(mc.generic_matches.len(), 10, "expected all 10 multi-ext & arcade ROMs: {:?}", mc.generic_matches);

    let lib = Library::new(base.clone());
    let store = Store::new(&lib);
    let (cards, caches) = list_rom_cards(&base, &mounted);
    let games = build_rom_games(
        &empty_rules,
        &cards,
        &caches,
        None,
        &[],
        &lib,
        &HashSet::new(),
        "zh-CN",
    );
    assert_eq!(games.len(), 10);

    let expectations: &[(&str, &str)] = &[
        ("放浪冒险谭.PBP", "rom/game.pbp"),
        ("CrisisCore.ISO", "rom/game.iso"),
        ("Sonic.CDI", "rom/game.cdi"),
        ("DraculaX.CHD", "rom/game.chd"),
        ("Zelda.FDS", "rom/game.fds"),
        ("celeste.p8", "rom/game.p8"),
        ("packed.zip", "rom/game.p8.png"),
        ("SFIII3.ZIP", "rom/sfiii3.zip"),
        ("kof97.7z", "rom/kof97.7z"),
        ("mvsc2.zip", "rom/mvsc2.zip"),
    ];

    for &(file_suffix, expected_entry) in expectations {
        let row = games
            .iter()
            .find(|g| g.primary_path.ends_with(file_suffix))
            .unwrap_or_else(|| panic!("missing game row for {file_suffix}"));
        let shell_id = provision_direct_launch_shell(&base, &lib, &store, row, None, &mounted)
            .unwrap_or_else(|e| panic!("provision failed for {file_suffix}: {e}"));
        let installed = lib.get(&shell_id).unwrap();
        assert_eq!(
            installed.manifest.entry, expected_entry,
            "synthesized manifest.entry mismatch for {file_suffix}"
        );
        assert_eq!(
            installed.manifest.assets[0].mount, expected_entry,
            "synthesized asset mount mismatch for {file_suffix}"
        );
        assert!(
            installed.dir.join(expected_entry).is_file(),
            "placeholder file {expected_entry} must exist for {file_suffix}"
        );

        let prepared = local_assets::prepare_launch(&lib, &installed, &mounted, false)
            .unwrap_or_else(|e| panic!("prepare_launch failed for {file_suffix}: {e}"));
        assert_eq!(
            prepared.effective_entry, None,
            "freshly provisioned shell for {file_suffix} already has matching entry"
        );
        let plan = prepared.mount_plan.expect("mount_plan");
        assert_eq!(plan.binds.len(), 1);
        assert!(
            plan.binds[0].target.ends_with(expected_entry),
            "bind target {} must end with {expected_entry}",
            plan.binds[0].target.display()
        );
        if file_suffix == "packed.zip" {
            assert!(
                plan.binds[0].source.to_string_lossy().ends_with(".p8.png"),
                "extracted rom-cache file must keep .p8.png double extension: {}",
                plan.binds[0].source.display()
            );
        }
    }

    let _ = fs::remove_dir_all(&base);
}

fn make_raw_single_entry_zip(raw_name: &[u8], payload: &[u8], flags: u16) -> Vec<u8> {
    let mut crc = flate2::Crc::new();
    crc.update(payload);
    let crc32 = crc.sum();
    let mut enc = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(payload).unwrap();
    let comp = enc.finish().unwrap();

    let mut out = Vec::new();
    out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
    out.extend_from_slice(&20u16.to_le_bytes());
    out.extend_from_slice(&flags.to_le_bytes());
    out.extend_from_slice(&8u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&crc32.to_le_bytes());
    out.extend_from_slice(&(comp.len() as u32).to_le_bytes());
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(&(raw_name.len() as u16).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(raw_name);
    out.extend_from_slice(&comp);

    let cd_offset = out.len() as u32;
    let mut cd = Vec::new();
    cd.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
    cd.extend_from_slice(&0x0314u16.to_le_bytes());
    cd.extend_from_slice(&20u16.to_le_bytes());
    cd.extend_from_slice(&flags.to_le_bytes());
    cd.extend_from_slice(&8u16.to_le_bytes());
    cd.extend_from_slice(&0u32.to_le_bytes());
    cd.extend_from_slice(&crc32.to_le_bytes());
    cd.extend_from_slice(&(comp.len() as u32).to_le_bytes());
    cd.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    cd.extend_from_slice(&(raw_name.len() as u16).to_le_bytes());
    cd.extend_from_slice(&0u16.to_le_bytes());
    cd.extend_from_slice(&0u16.to_le_bytes());
    cd.extend_from_slice(&0u16.to_le_bytes());
    cd.extend_from_slice(&0u16.to_le_bytes());
    cd.extend_from_slice(&((0o100644u32) << 16).to_le_bytes());
    cd.extend_from_slice(&0u32.to_le_bytes());
    cd.extend_from_slice(raw_name);

    let cd_size = cd.len() as u32;
    out.extend_from_slice(&cd);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

#[test]
fn generic_single_rom_zip_prefers_outer_title_decodes_gbk_sjis_and_preserves_b64_and_ota_compat() {
    use base64::Engine as _;

    let base = temp_dir("generic-zip-gbk-title");
    let card = base.join("tf2");
    for dir in ["Roms/FC", "Roms/GBC", "Roms/GBA"] {
        fs::create_dir_all(card.join(dir)).unwrap();
    }

    // Real-world Topic #276 samples:
    // 1. NES: GBK "1.古巴战士无闪烁不死H.nes" inside "g古巴战士无闪烁不死H.zip"
    let gbk_nes_raw: &[u8] = b"1.\xb9\xc5\xb0\xcd\xd5\xbd\xca\xbf\xce\xde\xc9\xc1\xcb\xb8\xb2\xbb\xcb\xc0H.nes";
    let gbk_nes_payload = b"NES\x1aGUBA_ROM_PAYLOAD";
    fs::write(
        card.join("Roms/FC/g古巴战士无闪烁不死H.zip"),
        make_raw_single_entry_zip(gbk_nes_raw, gbk_nes_payload, 0),
    )
    .unwrap();

    // 2. GBC: GBK "1942[无敌版].gbc" inside "1942[无敌版].zip"
    let gbk_gbc_raw: &[u8] = b"1942[\xce\xde\xb5\xd0\xb0\xe6].gbc";
    let gbk_gbc_payload = b"GBC_1942_INVINCIBLE_PAYLOAD";
    fs::write(
        card.join("Roms/GBC/1942[无敌版].zip"),
        make_raw_single_entry_zip(gbk_gbc_raw, gbk_gbc_payload, 0),
    )
    .unwrap();

    // 3. GBA: ASCII "hack013.gba" inside "G 哥基拉统治.zip"
    let gba_payload = b"GBA_GODZILLA_HACK013_PAYLOAD";
    fs::write(
        card.join("Roms/GBA/G 哥基拉统治.zip"),
        make_raw_single_entry_zip(b"hack013.gba", gba_payload, 0),
    )
    .unwrap();

    // 4. NES: Shift-JIS "スーパーマリオ ソ.nes" (with 0x5C trail byte in ソ)
    let sjis_nes_raw: &[u8] = b"\x83\x58\x81\x5b\x83\x70\x81\x5b\x83\x7d\x83\x8a\x83\x49 \x83\x5c.nes";
    let sjis_nes_payload = b"NES\x1aSJIS_0X5C_PAYLOAD";
    fs::write(
        card.join("Roms/FC/超级马里奥(日版).zip"),
        make_raw_single_entry_zip(sjis_nes_raw, sjis_nes_payload, 0),
    )
    .unwrap();

    // 5. Nested `.zip` inside GBA folder must be rejected by unified `find_single_rom_in_zip`.
    fs::write(
        card.join("Roms/GBA/nested_bad.zip"),
        make_raw_single_entry_zip(b"inner.zip", b"PK\x05\x06", 0),
    )
    .unwrap();

    let card_canon = fs::canonicalize(&card).unwrap();
    let vol = VolumeInfo {
        key: "uuid:GBK-TITLE-TF2".into(),
        label: "TF2".into(),
        mount_root: card_canon,
    };
    let mounted = MountedVolumes::from_volumes(vec![vol.clone()]);
    let cancel = AtomicBool::new(false);
    local_assets::refresh_volume_file_index(
        &base,
        std::slice::from_ref(&vol),
        &mounted,
        None,
        ScanMode::Fast,
        &cancel,
        &mut |_| {},
    )
    .unwrap();
    install_mock_runtime(&base, "io.gizlet.runtime-rag", "github.com/gizlet/runtime-rag");

    let empty_rules = RomRulesCache::default();
    let mc = match_mounted_volume_and_save(&base, &empty_rules, &vol, ScanMode::Fast, &cancel)
        .unwrap()
        .expect("match cache");
    assert_eq!(mc.generic_matches.len(), 4, "expected 4 valid single-ROM zips: {:?}", mc.generic_matches);

    let nes_gm = mc
        .generic_matches
        .iter()
        .find(|m| m.display_path.ends_with("g古巴战士无闪烁不死H.zip"))
        .expect("GBK NES match");
    assert_eq!(nes_gm.title, "g古巴战士无闪烁不死H");
    assert_eq!(nes_gm.zip_entry.as_deref(), Some("1.古巴战士无闪烁不死H.nes"));
    assert_eq!(
        nes_gm.zip_entry_b64.as_deref(),
        Some(base64::engine::general_purpose::STANDARD.encode(gbk_nes_raw).as_str())
    );

    let gbc_gm = mc
        .generic_matches
        .iter()
        .find(|m| m.display_path.ends_with("1942[无敌版].zip"))
        .expect("GBK GBC match");
    assert_eq!(gbc_gm.title, "1942[无敌版]");
    assert_eq!(gbc_gm.zip_entry.as_deref(), Some("1942[无敌版].gbc"));
    assert_eq!(
        gbc_gm.zip_entry_b64.as_deref(),
        Some(base64::engine::general_purpose::STANDARD.encode(gbk_gbc_raw).as_str())
    );

    let gba_gm = mc
        .generic_matches
        .iter()
        .find(|m| m.display_path.ends_with("G 哥基拉统治.zip"))
        .expect("GBA hack013 match");
    assert_eq!(gba_gm.title, "G 哥基拉统治");
    assert_eq!(gba_gm.zip_entry.as_deref(), Some("hack013.gba"));
    assert_eq!(gba_gm.zip_entry_b64, None);

    let sjis_gm = mc
        .generic_matches
        .iter()
        .find(|m| m.display_path.ends_with("超级马里奥(日版).zip"))
        .expect("Shift-JIS NES match");
    assert_eq!(sjis_gm.title, "超级马里奥(日版)");
    assert_eq!(sjis_gm.zip_entry.as_deref(), Some("スーパーマリオ ソ.nes"));
    assert_eq!(
        sjis_gm.zip_entry_b64.as_deref(),
        Some(base64::engine::general_purpose::STANDARD.encode(sjis_nes_raw).as_str())
    );

    let lib = Library::new(base.clone());
    let store = Store::new(&lib);
    let (cards, caches) = list_rom_cards(&base, &mounted);
    let games = build_rom_games(
        &empty_rules,
        &cards,
        &caches,
        None,
        &[],
        &lib,
        &HashSet::new(),
        "zh-CN",
    );

    // Provision & launch GBK GBC, ASCII GBA, and Shift-JIS NES shells and verify extracted bytes.
    for &(suffix, expected_title, expected_payload, expect_b64) in &[
        ("1942[无敌版].zip", "1942[无敌版]", gbk_gbc_payload.as_slice(), true),
        ("G 哥基拉统治.zip", "G 哥基拉统治", gba_payload.as_slice(), false),
        ("超级马里奥(日版).zip", "超级马里奥(日版)", sjis_nes_payload.as_slice(), true),
    ] {
        let row = games
            .iter()
            .find(|g| g.primary_path.ends_with(suffix))
            .unwrap_or_else(|| panic!("missing row for {suffix}"));
        assert_eq!(row.name, expected_title);
        let shell_id = provision_direct_launch_shell(&base, &lib, &store, row, None, &mounted)
            .unwrap_or_else(|e| panic!("provision failed for {suffix}: {e}"));
        let bindings = local_assets::load_bindings(&base);
        let slot = &bindings.apps[&shell_id]["rom"];
        assert_eq!(slot.zip_entry_b64.is_some(), expect_b64, "zip_entry_b64 presence mismatch for {suffix}");

        let installed = lib.get(&shell_id).unwrap();
        let prepared = local_assets::prepare_launch(&lib, &installed, &mounted, false)
            .unwrap_or_else(|e| panic!("prepare_launch failed for {suffix}: {e}"));
        let plan = prepared.mount_plan.expect("mount_plan");
        assert_eq!(
            fs::read(&plan.binds[0].source).unwrap(),
            expected_payload,
            "extracted ROM bytes mismatch for {suffix}"
        );
    }

    // Pre-OTA backward compatibility:
    // (a) A pre-OTA schema-1 match cache with garbled inner `title` and missing `zip_entry_b64`
    //     immediately renders clean outer titles in `build_rom_games` without rescanning.
    let legacy_lossy_gbc = String::from_utf8_lossy(gbk_gbc_raw).into_owned();
    let pre_ota_cache = rom_catalog::VolumeMatchCache {
        schema: rom_catalog::ROM_MATCH_CACHE_SCHEMA,
        volume_key: vol.key.clone(),
        label: "TF2".into(),
        indexed_at: "2026-12-31T00:00:00Z".into(),
        scan_mode: ScanMode::Fast,
        rules_epoch: 0,
        rules_rev: 0,
        rules_hash: 0,
        offline_preview: false,
        generic_complete: false,
        results: Vec::new(),
        local_media: BTreeMap::new(),
        media_indexed: false,
        generic_matches: vec![
            rom_catalog::GenericRomMatch {
                synthetic_id: "io.gizlet.rom.gb.legacy000001".into(),
                platform: "gb".into(),
                title: "1942[\u{FFFD}\u{FFFD}\u{FFFD}]".into(),
                descriptor_repo: "gizlet.io/idy/rom-gb".into(),
                descriptor_id: "io.gizlet.platform.gb".into(),
                asset: "rom".into(),
                display_path: "Roms/GBC/1942[无敌版].zip".into(),
                zip_entry: Some(legacy_lossy_gbc.clone()),
                zip_entry_b64: None,
            },
            rom_catalog::GenericRomMatch {
                synthetic_id: "io.gizlet.rom.gba.legacy000002".into(),
                platform: "gba".into(),
                title: "hack013".into(),
                descriptor_repo: "gizlet.io/idy/rom-gba".into(),
                descriptor_id: "io.gizlet.platform.gba".into(),
                asset: "rom".into(),
                display_path: "Roms/GBA/G 哥基拉统治.zip".into(),
                zip_entry: Some("hack013.gba".into()),
                zip_entry_b64: None,
            },
        ],
    };
    rom_catalog::save_volume_match_cache(&base, &pre_ota_cache).unwrap();
    let (legacy_cards, legacy_caches) = list_rom_cards(&base, &mounted);
    let legacy_rows = build_rom_games(
        &empty_rules,
        &legacy_cards,
        &legacy_caches,
        None,
        &[],
        &lib,
        &HashSet::new(),
        "zh-CN",
    );
    let legacy_gbc_row = legacy_rows
        .iter()
        .find(|r| r.id == "io.gizlet.rom.gb.legacy000001")
        .expect("pre-OTA GBC row");
    assert_eq!(legacy_gbc_row.name, "1942[无敌版]", "pre-OTA cache must self-heal GBK title immediately");
    let legacy_gba_row = legacy_rows
        .iter()
        .find(|r| r.id == "io.gizlet.rom.gba.legacy000002")
        .expect("pre-OTA GBA row");
    assert_eq!(legacy_gba_row.name, "G 哥基拉统治", "pre-OTA cache must self-heal hack013 title immediately");

    // (b) Provisioning/launching from a pre-OTA binding (lossy `zip_entry`, `zip_entry_b64: None`)
    //     still locates and extracts the exact GBK member without breaking existing shells.
    let legacy_shell_id =
        provision_direct_launch_shell(&base, &lib, &store, legacy_gbc_row, None, &mounted)
            .expect("provision pre-OTA legacy GBK row");
    let legacy_installed = lib.get(&legacy_shell_id).unwrap();
    let legacy_prepared = local_assets::prepare_launch(&lib, &legacy_installed, &mounted, false)
        .expect("pre-OTA binding with lossy zip_entry and zip_entry_b64=None must still launch");
    assert_eq!(
        fs::read(&legacy_prepared.mount_plan.unwrap().binds[0].source).unwrap(),
        gbk_gbc_payload
    );

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn rescanning_installed_gbk_and_sjis_zip_preserves_synthetic_id_and_saves() {
    use sha2::{Digest, Sha256};

    let base = temp_dir("generic-zip-save-identity");
    let card = base.join("tf2");
    fs::create_dir_all(card.join("Roms/GBC")).unwrap();
    fs::create_dir_all(card.join("Roms/FC")).unwrap();

    let gbk_gbc_raw: &[u8] = b"1942[\xce\xde\xb5\xd0\xb0\xe6].gbc";
    let gbk_gbc_payload = b"GBC_1942_SAVED_PROGRESS_ROM";
    fs::write(
        card.join("Roms/GBC/1942[无敌版].zip"),
        make_raw_single_entry_zip(gbk_gbc_raw, gbk_gbc_payload, 0),
    )
    .unwrap();

    let sjis_nes_raw: &[u8] = b"\x83\x58\x81\x5b\x83\x70\x81\x5b\x83\x7d\x83\x8a\x83\x49 \x83\x5c.nes";
    let sjis_nes_payload = b"NES\x1aSJIS_SAVED_PROGRESS_ROM";
    fs::write(
        card.join("Roms/FC/超级马里奥(日版).zip"),
        make_raw_single_entry_zip(sjis_nes_raw, sjis_nes_payload, 0),
    )
    .unwrap();

    let card_canon = fs::canonicalize(&card).unwrap();
    let vol = VolumeInfo {
        key: "uuid:SAVE-ID-TF2".into(),
        label: "TF2".into(),
        mount_root: card_canon,
    };
    let mounted = MountedVolumes::from_volumes(vec![vol.clone()]);
    let cancel = AtomicBool::new(false);
    local_assets::refresh_volume_file_index(
        &base,
        std::slice::from_ref(&vol),
        &mounted,
        None,
        ScanMode::Fast,
        &cancel,
        &mut |_| {},
    )
    .unwrap();
    install_mock_runtime(&base, "io.gizlet.runtime-rag", "github.com/gizlet/runtime-rag");

    let legacy_synthetic_id = |plat: &str, rel: &str, raw_entry: &[u8]| -> String {
        let lossy = String::from_utf8_lossy(raw_entry);
        let key = format!(
            "{plat}\0{}\0{}\0{}",
            vol.key.to_ascii_lowercase(),
            rel.replace('\\', "/").to_ascii_lowercase(),
            lossy.replace('\\', "/").to_ascii_lowercase()
        );
        let digest = Sha256::digest(key.as_bytes());
        let mut hex = String::with_capacity(12);
        for b in &digest[..6] {
            use std::fmt::Write as _;
            let _ = write!(&mut hex, "{b:02x}");
        }
        format!("io.gizlet.rom.{plat}.{hex}")
    };

    let pre_ota_gbc_id = legacy_synthetic_id("gb", "Roms/GBC/1942[无敌版].zip", gbk_gbc_raw);
    let pre_ota_nes_id = legacy_synthetic_id("nes", "Roms/FC/超级马里奥(日版).zip", sjis_nes_raw);

    let lib = Library::new(base.clone());
    let store = Store::new(&lib);
    let empty_rules = RomRulesCache::default();

    // Simulate a pre-OTA installed direct-launch shell + user save file under `lib.saves(id)`.
    let pre_ota_cache = rom_catalog::VolumeMatchCache {
        schema: rom_catalog::ROM_MATCH_CACHE_SCHEMA,
        volume_key: vol.key.clone(),
        label: "TF2".into(),
        indexed_at: "2026-12-31T00:00:00Z".into(),
        scan_mode: ScanMode::Fast,
        rules_epoch: 0,
        rules_rev: 0,
        rules_hash: 0,
        offline_preview: false,
        generic_complete: false,
        results: Vec::new(),
        local_media: BTreeMap::new(),
        media_indexed: false,
        generic_matches: vec![
            rom_catalog::GenericRomMatch {
                synthetic_id: pre_ota_gbc_id.clone(),
                platform: "gb".into(),
                title: "1942[\u{FFFD}\u{FFFD}\u{FFFD}]".into(),
                descriptor_repo: "gizlet.io/idy/rom-gb".into(),
                descriptor_id: "io.gizlet.platform.gb".into(),
                asset: "rom".into(),
                display_path: "Roms/GBC/1942[无敌版].zip".into(),
                zip_entry: Some(String::from_utf8_lossy(gbk_gbc_raw).into_owned()),
                zip_entry_b64: None,
            },
            rom_catalog::GenericRomMatch {
                synthetic_id: pre_ota_nes_id.clone(),
                platform: "nes".into(),
                title: "pre-ota-sjis".into(),
                descriptor_repo: "gizlet.io/idy/rom-nes".into(),
                descriptor_id: "io.gizlet.platform.nes".into(),
                asset: "rom".into(),
                display_path: "Roms/FC/超级马里奥(日版).zip".into(),
                zip_entry: Some(String::from_utf8_lossy(sjis_nes_raw).into_owned()),
                zip_entry_b64: None,
            },
        ],
    };
    rom_catalog::save_volume_match_cache(&base, &pre_ota_cache).unwrap();
    let (pre_cards, pre_caches) = list_rom_cards(&base, &mounted);
    let pre_rows = build_rom_games(
        &empty_rules,
        &pre_cards,
        &pre_caches,
        None,
        &[],
        &lib,
        &HashSet::new(),
        "zh-CN",
    );
    for row in &pre_rows {
        let id = provision_direct_launch_shell(&base, &lib, &store, row, None, &mounted)
            .expect("provision pre-OTA shell");
        let save_dir = lib.saves(&id);
        fs::create_dir_all(&save_dir).unwrap();
        fs::write(save_dir.join("game.srm"), format!("SAVE:{id}")).unwrap();
    }

    // Perform a full post-OTA rescan: decoded `zip_entry` changes to clean UTF-8,
    // yet synthetic IDs MUST remain identical so installed shells and saves stay linked.
    let mc = match_mounted_volume_and_save(&base, &empty_rules, &vol, ScanMode::Fast, &cancel)
        .unwrap()
        .expect("post-OTA rescan match cache");
    assert_eq!(mc.generic_matches.len(), 2);

    let gbc_gm = mc
        .generic_matches
        .iter()
        .find(|m| m.display_path.ends_with("1942[无敌版].zip"))
        .unwrap();
    assert_eq!(gbc_gm.synthetic_id, pre_ota_gbc_id, "GBK zip synthetic_id must survive rescan");
    assert_eq!(gbc_gm.zip_entry.as_deref(), Some("1942[无敌版].gbc"));
    assert!(gbc_gm.zip_entry_b64.is_some());

    let nes_gm = mc
        .generic_matches
        .iter()
        .find(|m| m.display_path.ends_with("超级马里奥(日版).zip"))
        .unwrap();
    assert_eq!(nes_gm.synthetic_id, pre_ota_nes_id, "Shift-JIS zip synthetic_id must survive rescan");
    assert_eq!(nes_gm.zip_entry.as_deref(), Some("スーパーマリオ ソ.nes"));
    assert!(nes_gm.zip_entry_b64.is_some());

    let installed_apps = lib.scan();
    let (post_cards, post_caches) = list_rom_cards(&base, &mounted);
    let post_rows = build_rom_games(
        &empty_rules,
        &post_cards,
        &post_caches,
        None,
        &installed_apps,
        &lib,
        &HashSet::new(),
        "zh-CN",
    );
    assert_eq!(post_rows.len(), 2);
    for (expected_id, expected_title, expected_payload) in [
        (&pre_ota_gbc_id, "1942[无敌版]", gbk_gbc_payload.as_slice()),
        (&pre_ota_nes_id, "超级马里奥(日版)", sjis_nes_payload.as_slice()),
    ] {
        let row = post_rows
            .iter()
            .find(|r| &r.id == expected_id)
            .unwrap_or_else(|| panic!("missing rescanned row for {expected_id}"));
        assert_eq!(row.name, expected_title);
        assert!(row.installed, "rescanned row must stay linked to existing installed shell");
        assert_eq!(row.state, RomGameState::ReadyInstalled);
        assert_eq!(
            fs::read_to_string(lib.saves(&row.id).join("game.srm")).unwrap(),
            format!("SAVE:{expected_id}"),
            "existing save file must remain attached to rescanned row ID"
        );
        let pkg = lib.get(&row.id).unwrap();
        let prepared = local_assets::prepare_launch(&lib, &pkg, &mounted, false)
            .expect("existing installed shell must still launch cleanly after rescan");
        assert_eq!(
            fs::read(&prepared.mount_plan.unwrap().binds[0].source).unwrap(),
            expected_payload
        );
    }

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn generic_platform_descriptor_cannot_be_launched_or_auto_bound() {
    use gizlet_packages::apps::{device_target, Library};
    use gizlet_packages::local_assets::{self, MountedVolumes, ScanMode, VolumeInfo};
    use gizlet_packages::store::Package;

    let base = temp_dir("generic-descriptor-guards");
    let card = base.join("tf2");
    fs::create_dir_all(card.join("roms/nes")).unwrap();
    fs::write(card.join("roms/nes/contra.nes"), b"NES\x1a123456789012").unwrap();
    fs::write(card.join("roms/nes/mario.nes"), b"NES\x1a987654321098").unwrap();
    let card_canon = fs::canonicalize(&card).unwrap();

    let lib = Library::new(base.clone());
    // Install shared runtime + generic platform descriptor `io.gizlet.platform.nes`.
    let rt_dir = lib.runtimes_dir().join("io.gizlet.runtime-rag");
    fs::create_dir_all(&rt_dir).unwrap();
    fs::write(
        rt_dir.join("manifest.json"),
        serde_json::json!({
            "schema": 3,
            "id": "io.gizlet.runtime-rag",
            "name": "RetroArch Gizlet",
            "version": "1.0.0",
            "kind": "runtime",
            "target": device_target(),
            "tier": "lite",
            "entry": "bin/run",
            "rootfs": "rootfs.sqfs",
        })
        .to_string(),
    )
    .unwrap();
    let desc_dir = lib.apps_rw_dir().join("io.gizlet.platform.nes");
    fs::create_dir_all(&desc_dir).unwrap();
    fs::write(
        desc_dir.join("manifest.json"),
        serde_json::json!({
            "schema": 5,
            "id": "io.gizlet.platform.nes",
            "name": "NES",
            "version": "1.0.0",
            "kind": "app",
            "category": "game",
            "platform": "nes",
            "target": device_target(),
            "tier": "lite",
            "runner": "io.gizlet.runtime-rag",
            "args": ["--core", "nestopia"],
            "entry": "rom/game.nes",
            "assets": [{
                "name": "rom",
                "kind": "file",
                "mount": "rom/game.nes",
                "download": false,
                "required": true,
                "generic": true,
                "detect": [{ "extensions": [".nes"] }]
            }]
        })
        .to_string(),
    )
    .unwrap();

    // 1. `Library::open_for_run` must refuse launching a shared platform ROM descriptor directly.
    let err = lib
        .open_for_run("io.gizlet.platform.nes")
        .expect_err("generic platform descriptor must never open_for_run");
    assert!(
        err.contains("shared platform ROM descriptor"),
        "unexpected open_for_run error: {err}"
    );

    // 2. Local asset rule sync and auto-binding entrypoints must all skip generic descriptors.
    let desc_app = lib.get("io.gizlet.platform.nes").unwrap();
    assert!(desc_app.manifest.is_generic_rom_descriptor());

    let rules = local_assets::sync_local_rules(&lib).unwrap();
    assert!(
        !rules.entries.iter().any(|e| e.id == "io.gizlet.platform.nes"),
        "sync_local_rules must not emit installed rules for generic platform descriptors"
    );

    let vol = VolumeInfo {
        key: "uuid:GUARD-TF2".into(),
        label: "TF2".into(),
        mount_root: card_canon,
    };
    let mounted = MountedVolumes::from_volumes(vec![vol.clone()]);
    let cancel = AtomicBool::new(false);
    local_assets::refresh_volume_file_index(
        &base,
        std::slice::from_ref(&vol),
        &mounted,
        None,
        ScanMode::Fast,
        &cancel,
        &mut |_| {},
    )
    .unwrap();

    assert_eq!(
        local_assets::bind_installed_app_from_cache(&base, &desc_app.manifest, &mounted).unwrap(),
        0
    );
    assert_eq!(
        local_assets::bind_single_app_from_file_index(&base, &desc_app.manifest, &mounted).unwrap(),
        0
    );
    let bindings = local_assets::load_bindings(&base);
    assert!(
        !bindings.apps.contains_key("io.gizlet.platform.nes"),
        "generic platform descriptor must never acquire an auto-binding"
    );

    // 3. Store `Package` deserializes `generic = true` on asset specs.
    let store_pkg: Package = serde_json::from_value(serde_json::json!({
        "file": "rom-nes.gzl",
        "target": device_target(),
        "tier": "lite",
        "assets": [{
            "name": "rom",
            "mount": "rom/game.nes",
            "kind": "file",
            "download": false,
            "required": true,
            "generic": true,
            "detect": [{ "extensions": [".nes"] }]
        }]
    }))
    .unwrap();
    assert!(store_pkg.is_generic_rom_descriptor());

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn t329_one_to_one_collision_spillover_isolates_hacks_and_saves() {
    use gizlet_packages::rom_overrides::RomOverridesFile;

    let base = temp_dir("t329-collision-spillover");
    let card = base.join("tf2");
    fs::create_dir_all(card.join("roms/gba")).unwrap();

    // Three GBA ROMs all sharing GBA Header Code `BPRE` at offset 172:
    // 1. Original FireRed
    // 2. AshGray hack
    // 3. Radical Red hack
    let make_gba = |tag: &[u8]| {
        let mut buf = vec![0u8; 256];
        buf[172..176].copy_from_slice(b"BPRE");
        buf[200..200 + tag.len()].copy_from_slice(tag);
        buf
    };
    fs::write(card.join("roms/gba/口袋妖怪-火红.gba"), make_gba(b"ORIG")).unwrap();
    fs::write(card.join("roms/gba/圣灰改版.gba"), make_gba(b"ASHG")).unwrap();
    fs::write(card.join("roms/gba/激进红4.1汉化.gba"), make_gba(b"RADR")).unwrap();

    install_mock_runtime(&base, "io.gizlet.runtime-rag", "github.com/gizlet/runtime-rag");

    let card_canon = fs::canonicalize(&card).unwrap();
    let vol = VolumeInfo {
        key: "uuid:T329-TF2".into(),
        label: "TF2".into(),
        mount_root: card_canon,
    };
    let mounted = MountedVolumes::from_volumes(vec![vol.clone()]);
    let cancel = AtomicBool::new(false);
    local_assets::refresh_volume_file_index(
        &base,
        std::slice::from_ref(&vol),
        &mounted,
        None,
        ScanMode::Fast,
        &cancel,
        &mut |_| {},
    )
    .unwrap();

    let mut firered_names = BTreeMap::new();
    firered_names.insert("zh-CN".into(), "口袋妖怪 火红".into());
    let firered_rule = RomRuleEntry {
        repo: "gizlet.io/idy/gba-pokemon-firered".into(),
        id: "io.gizlet.gba.pokemon-firered".into(),
        name: "Pokemon FireRed".into(),
        names: firered_names,
        platform: Some("gba".into()),
        tags: vec!["rpg".into()],
        color: Some("#d9484d".into()),
        device_icon_url: None,
        asset: "rom".into(),
        kind: AssetKind::File,
        mount: "rom/game.gba".into(),
        required: true,
        download: false,
        runner: Some("github.com/gizlet/runtime-rag".into()),
        runner_id: Some("io.gizlet.runtime-rag".into()),
        runtimes: vec!["github.com/gizlet/runtime-rag".into()],
        args: vec!["--core".into(), "mgba".into()],
        entry: Some("rom/game.gba".into()),
        can_direct_launch: true,
        generic: false,
        downloads: 1000,
        fame: 500,
        detect: vec![DetectRule {
            extensions: vec![".gba".into()],
            checks: vec![DetectCheck {
                offset: Some(172),
                equals: Some(StringOrVec(vec!["BPRE".into()])),
                ..Default::default()
            }],
            ..Default::default()
        }],
    };
    let rules = RomRulesCache {
        schema: ROM_RULES_SCHEMA,
        epoch: 1,
        rev: 100,
        updated_at: "2027-01-01T00:00:00Z".into(),
        entries: vec![firered_rule],
        shard_revs: BTreeMap::from([("gba".into(), 100)]),
    };

    let mc = match_mounted_volume_and_save(&base, &rules, &vol, ScanMode::Fast, &cancel)
        .unwrap()
        .expect("match cache");
    assert!(mc.generic_complete);

    let lib = Library::new(base.clone());
    let store = Store::new(&lib);
    let (cards, caches) = list_rom_cards(&base, &mounted);
    let runtime_specs = HashSet::from([
        "io.gizlet.runtime-rag".to_string(),
        "github.com/gizlet/runtime-rag".to_string(),
    ]);
    let built = rom_catalog::build_rom_games_full(
        &rules,
        &cards,
        &caches,
        None,
        &[],
        &runtime_specs,
        &HashSet::new(),
        &local_assets::AssetBindings::default(),
        &RomOverridesFile::default(),
        "zh-CN",
    );
    // ALL THREE ROMs must be visible — ZERO vanished hacks!
    assert_eq!(built.games.len(), 3, "FireRed + 2 hacks must all appear: {:?}", built.games);

    let exact_fr = built
        .games
        .iter()
        .find(|g| g.id == "io.gizlet.gba.pokemon-firered")
        .expect("original FireRed wins exact shell");
    assert!(exact_fr.primary_path.contains("火红"));
    assert!(exact_fr.exact_source.is_some());

    let spilled: Vec<_> = built
        .games
        .iter()
        .filter(|g| g.id.starts_with("io.gizlet.rom.gba."))
        .collect();
    assert_eq!(spilled.len(), 2, "both hacks must spill to independent synthetic IDs");
    assert_ne!(spilled[0].id, spilled[1].id, "each hack gets its own isolated app_id & saves dir");

    // Provisioning the exact winner and one spilled hack binds each strictly to its own file!
    let fr_id = provision_direct_launch_shell(&base, &lib, &store, exact_fr, None, &mounted).unwrap();
    let hack_id = provision_direct_launch_shell(&base, &lib, &store, spilled[0], None, &mounted).unwrap();
    assert_ne!(fr_id, hack_id);
    let bindings = local_assets::load_bindings(&base);
    assert!(bindings.apps[&fr_id]["rom"].path.contains("火红"));
    assert!(!bindings.apps[&hack_id]["rom"].path.contains("火红"));

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn t329_additional_binding_and_orthogonal_manual_tab_and_t337_saves() {
    use gizlet_packages::rom_overrides::{self, AdditionalBinding, ManualRomEntry};
    use gizlet_packages::rom_saves::{
        self, SaveImportAction, SaveImportMode, SaveImportState,
    };

    let base = temp_dir("t329-t337-e2e");
    let card = base.join("tf2");
    fs::create_dir_all(card.join("roms/gba")).unwrap();
    fs::create_dir_all(card.join("roms/nds")).unwrap();
    fs::create_dir_all(card.join("roms/n64")).unwrap();

    // Unmatched GBA ROM + legacy .sav + .rtc next to it.
    fs::write(card.join("roms/gba/0042_晓月汉化.gba"), b"GBA_UNMATCHED_CN_HACK").unwrap();
    fs::write(card.join("roms/gba/0042_晓月汉化.sav"), b"LEGACY_ARIA_SAVE_V1").unwrap();
    fs::write(card.join("roms/gba/0042_晓月汉化.rtc"), b"LEGACY_ARIA_RTC_V1").unwrap();
    // Rejected legacy formats: DraStic .dsv and raw N64 .sav must NEVER be discovered.
    fs::write(card.join("roms/nds/dq9.nds"), b"NDS_ROM").unwrap();
    fs::write(card.join("roms/nds/dq9.dsv"), b"DRASTIC_SAVE").unwrap();
    fs::write(card.join("roms/n64/mario64.z64"), b"N64_ROM").unwrap();
    fs::write(card.join("roms/n64/mario64.sav"), b"RAW_N64_EEPROM").unwrap();

    install_mock_runtime(&base, "io.gizlet.runtime-rag", "github.com/gizlet/runtime-rag");

    let card_canon = fs::canonicalize(&card).unwrap();
    let vol = VolumeInfo {
        key: "uuid:E2E-TF2".into(),
        label: "TF2".into(),
        mount_root: card_canon,
    };
    let mounted = MountedVolumes::from_volumes(vec![vol.clone()]);
    let cancel = AtomicBool::new(false);
    local_assets::refresh_volume_file_index(
        &base,
        std::slice::from_ref(&vol),
        &mounted,
        None,
        ScanMode::Fast,
        &cancel,
        &mut |_| {},
    )
    .unwrap();

    let mut aria_names = BTreeMap::new();
    aria_names.insert("zh-CN".into(), "恶魔城：晓月圆舞曲".into());
    let aria_rule = RomRuleEntry {
        repo: "gizlet.io/idy/gba-castlevania-aria".into(),
        id: "io.gizlet.gba.castlevania-aria".into(),
        name: "Castlevania: Aria of Sorrow".into(),
        names: aria_names,
        platform: Some("gba".into()),
        tags: vec!["act".into()],
        color: Some("#6f63e6".into()),
        device_icon_url: None,
        asset: "rom".into(),
        kind: AssetKind::File,
        mount: "rom/aria.gba".into(),
        required: true,
        download: false,
        runner: Some("github.com/gizlet/runtime-rag".into()),
        runner_id: Some("io.gizlet.runtime-rag".into()),
        runtimes: vec!["github.com/gizlet/runtime-rag".into()],
        args: vec!["--core".into(), "mgba".into()],
        entry: Some("rom/aria.gba".into()),
        can_direct_launch: true,
        generic: false,
        downloads: 500,
        fame: 200,
        detect: vec![DetectRule {
            extensions: vec![".gba".into()],
            sha256: vec!["0000000000000000000000000000000000000000000000000000000000000000".into()],
            ..Default::default()
        }],
    };
    let rules = RomRulesCache {
        schema: ROM_RULES_SCHEMA,
        epoch: 1,
        rev: 101,
        updated_at: "2027-01-01T00:00:00Z".into(),
        entries: vec![aria_rule],
        shard_revs: BTreeMap::from([("gba".into(), 101)]),
    };

    match_mounted_volume_and_save(&base, &rules, &vol, ScanMode::Fast, &cancel).unwrap();
    let (cards, caches) = list_rom_cards(&base, &mounted);
    let runtime_specs = HashSet::from([
        "io.gizlet.runtime-rag".to_string(),
        "github.com/gizlet/runtime-rag".to_string(),
    ]);

    // 1. Initially unmatched -> appears as generic ROM with `io.gizlet.rom.gba.*`.
    let built0 = rom_catalog::build_rom_games_full(
        &rules,
        &cards,
        &caches,
        None,
        &[],
        &runtime_specs,
        &HashSet::new(),
        &local_assets::AssetBindings::default(),
        &rom_overrides::RomOverridesFile::default(),
        "zh-CN",
    );
    let gba_gen = built0
        .games
        .iter()
        .find(|g| g.id.starts_with("io.gizlet.rom.gba."))
        .expect("unmatched gba generic row");
    assert!(!built0.auto_occupied_game_ids.contains("io.gizlet.gba.castlevania-aria"));

    // 2. Pure positive Additional Binding attaches `0042_晓月汉化.gba` to unclaimed `castlevania-aria`.
    let fk = rom_overrides::rom_file_key("uuid:E2E-TF2", "roms/gba/0042_晓月汉化.gba", None, None);
    let (ov, _) = rom_overrides::update(&base, |ov| {
        ov.set_additional_binding(
            fk.clone(),
            AdditionalBinding {
                repo: "gizlet.io/idy/gba-castlevania-aria".into(),
                id: "io.gizlet.gba.castlevania-aria".into(),
                volume_key: Some("uuid:E2E-TF2".into()),
                display_path: Some("roms/gba/0042_晓月汉化.gba".into()),
                zip_entry: None,
                zip_entry_b64: None,
            },
        );
        // 3. Orthogonal Manual Tab entry for the EXACT same file coexists without interfering!
        let mid = rom_overrides::manual_rom_synthetic_id(
            "gba",
            "github.com/gizlet/runtime-rag",
            &["--core".into(), "mgba".into()],
            "uuid:E2E-TF2",
            "roms/gba/0042_晓月汉化.gba",
            None,
            None,
        );
        ov.upsert_manual_game(ManualRomEntry {
            id: mid,
            platform: "gba".into(),
            runner: "github.com/gizlet/runtime-rag".into(),
            runner_id: Some("io.gizlet.runtime-rag".into()),
            args: vec!["--core".into(), "mgba".into()],
            entry: Some("rom/game.gba".into()),
            volume_key: "uuid:E2E-TF2".into(),
            display_path: "roms/gba/0042_晓月汉化.gba".into(),
            zip_entry: None,
            zip_entry_b64: None,
            title: Some("我的自建晓月".into()),
        });
    })
    .unwrap();

    let built1 = rom_catalog::build_rom_games_full(
        &rules,
        &cards,
        &caches,
        None,
        &[],
        &runtime_specs,
        &HashSet::new(),
        &local_assets::AssetBindings::default(),
        &ov,
        "zh-CN",
    );
    let bound_aria = built1
        .games
        .iter()
        .find(|g| g.id == "io.gizlet.gba.castlevania-aria")
        .expect("additional binding must surface Store shell");
    assert!(bound_aria.exact_source.as_ref().is_some_and(|s| s.is_additional_binding));
    assert!(!built1.games.iter().any(|g| g.id == gba_gen.id), "old generic row replaced cleanly");

    let manual_rows = rom_catalog::build_manual_rom_games(
        &ov,
        &cards,
        &[],
        &runtime_specs,
        &HashSet::new(),
        "zh-CN",
    );
    assert_eq!(manual_rows.len(), 1);
    assert_eq!(manual_rows[0].name, "我的自建晓月");
    assert_eq!(manual_rows[0].runner_id.as_deref(), Some("io.gizlet.runtime-rag"));
    assert_eq!(manual_rows[0].state, RomGameState::ReadyDirectLaunch);

    // 4. T#337 Legacy battery save discovery & safe import (with exact entry stem `aria.srm`!).
    let lib = Library::new(base.clone());
    let mut all_games = built1.games.clone();
    all_games.extend(manual_rows.clone());
    let discovered = rom_saves::discover_saves_for_games(
        &base,
        lib.profile(),
        &mounted,
        &all_games,
        "zh-CN",
    );
    // Only GBA games (`castlevania-aria` + manual game) have valid `.sav`; NDS `.dsv` & N64 `.sav` are rejected!
    assert_eq!(discovered.len(), 2, "discovered: {discovered:?}");
    let aria_save = discovered
        .iter()
        .find(|c| c.app_id == "io.gizlet.gba.castlevania-aria")
        .expect("aria save candidate");
    assert_eq!(aria_save.state, SaveImportState::New);
    assert!(
        aria_save.target_path.ends_with("apps/io.gizlet.gba.castlevania-aria/saves/aria.srm"),
        "target stem must match Store entry `rom/aria.gba`, got {:?}",
        aria_save.target_path
    );
    assert_eq!(aria_save.companion_targets.len(), 1);

    let act1 = rom_saves::import_one_for_profile(&lib, lib.profile(), aria_save, SaveImportMode::NewOnly).unwrap();
    assert_eq!(act1, SaveImportAction::ImportedNew);
    assert_eq!(fs::read(&aria_save.target_path).unwrap(), b"LEGACY_ARIA_SAVE_V1");
    assert_eq!(fs::read(&aria_save.companion_targets[0].1).unwrap(), b"LEGACY_ARIA_RTC_V1");

    // Re-discovering sees AlreadySynced; modifying target sees Conflict -> AllWithBackup creates `.bak.*`.
    let mut dcache = rom_saves::DirCache::default();
    let again = rom_saves::discover_save_for_game(&base, lib.profile(), &mounted, bound_aria, "zh-CN", &mut dcache).unwrap();
    assert_eq!(again.state, SaveImportState::AlreadySynced);

    fs::write(&aria_save.target_path, b"NEWER_IN_GAME_SAVE").unwrap();
    let mut dcache2 = rom_saves::DirCache::default();
    let conflict = rom_saves::discover_save_for_game(&base, lib.profile(), &mounted, bound_aria, "zh-CN", &mut dcache2).unwrap();
    assert_eq!(conflict.state, SaveImportState::Conflict);
    assert_eq!(
        rom_saves::import_one_for_profile(&lib, lib.profile(), &conflict, SaveImportMode::NewOnly).unwrap(),
        SaveImportAction::SkippedConflict
    );
    assert_eq!(
        rom_saves::import_one_for_profile(&lib, lib.profile(), &conflict, SaveImportMode::AllWithBackup).unwrap(),
        SaveImportAction::ImportedWithBackup
    );
    let saves_dir = aria_save.target_path.parent().unwrap();
    let has_bak = fs::read_dir(saves_dir)
        .unwrap()
        .flatten()
        .any(|e| e.file_name().to_string_lossy().starts_with("aria.srm.bak."));
    assert!(has_bak, "conflict import must create .bak backup");

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn rom_index_offline_builtin_external_semver_gc_exemption_and_batch_shell_materialization() {
    use flate2::{write::GzEncoder, Compression};
    use gizlet_packages::rom_index::{
        self, load_active_rom_index, materialize_rom_shells_batch, RomIndexFile, RomIndexSource,
        ROM_INDEX_RUNTIME_ID, ROM_INDEX_SQFS_ENTRY,
    };
    use gizlet_packages::rom_media;

    let base = temp_dir("rom-index-e2e");
    let card = base.join("tf2");
    fs::create_dir_all(card.join("roms/nes/media/box2dfront")).unwrap();
    fs::create_dir_all(card.join("roms/nes/media/video")).unwrap();
    fs::write(card.join("roms/nes/Contra.nes"), b"NES\x1aCONTRA_INDEX_TEST").unwrap();
    let tiny_png: &[u8] = &[
        0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, // signature
        0x00, 0x00, 0x00, 0x0d, b'I', b'H', b'D', b'R', // IHDR
        0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x02, // 2x2
        0x08, 0x02, 0x00, 0x00, 0x00, 0xfd, 0xd4, 0x9a, 0x73,
    ];
    fs::write(card.join("roms/nes/media/box2dfront/Contra.png"), tiny_png).unwrap();
    let tiny_mp4 = b"\x00\x00\x00\x18ftypmp42\x00\x00\x00\x00mp42isom";
    fs::write(card.join("roms/nes/media/video/Contra.mp4"), tiny_mp4).unwrap();
    fs::write(
        card.join("roms/nes/metadata.pegasus.txt"),
        b"game: Contra\nfile: Contra.nes\nassets.boxFront: media/box2dfront/Contra.png\nassets.video: media/video/Contra.mp4\n",
    )
    .unwrap();

    let card_canon = fs::canonicalize(&card).unwrap();
    let vol = VolumeInfo {
        key: "uuid:ROM-INDEX-E2E".into(),
        label: "TF2".into(),
        mount_root: card_canon.clone(),
    };
    let mounted = MountedVolumes::from_volumes(vec![vol.clone()]);
    let lib = Library::new(base.clone());
    let store = Store::new(&lib);

    // 1. Built-in `gizlet-rom-index` works 100% offline with zero external runtime installed.
    let active_builtin = load_active_rom_index(&lib);
    assert_eq!(active_builtin.source, RomIndexSource::Builtin);
    assert!(!active_builtin.index.entries.is_empty());

    // 2. Installing a newer hidden `io.gizlet.runtime-rom-index` overrides built-in AND is exempt from GC.
    let rt_dir = lib.runtimes_dir().join(ROM_INDEX_RUNTIME_ID);
    fs::create_dir_all(&rt_dir).unwrap();
    fs::write(
        rt_dir.join("manifest.json"),
        serde_json::json!({
            "schema": 3,
            "kind": "runtime",
            "runtime": 1,
            "id": ROM_INDEX_RUNTIME_ID,
            "name": "Gizlet ROM Index",
            "version": "99.0.0",
            "tier": "lite",
            "target": apps::device_target(),
            "rootfs": "rom-index.sqfs"
        })
        .to_string(),
    )
    .unwrap();
    let custom_entry = RomRuleEntry {
        repo: "github.com/gizlet/nes-contra".into(),
        id: "io.gizlet.nes.contra".into(),
        platform: Some("nes".into()),
        name: "Contra".into(),
        names: BTreeMap::from([("zh-CN".into(), "魂斗罗".into())]),
        tags: vec!["action".into()],
        color: Some("#d9484d".into()),
        device_icon_url: None,
        runner: Some("github.com/gizlet/runtime-rag".into()),
        runner_id: None,
        runtimes: Vec::new(),
        args: vec!["--core".into(), "nestopia".into()],
        entry: Some("rom/game.nes".into()),
        can_direct_launch: true,
        asset: "rom".into(),
        kind: AssetKind::File,
        mount: "rom/game.nes".into(),
        required: true,
        download: false,
        generic: false,
        downloads: 0,
        fame: 0,
        detect: vec![DetectRule {
            extensions: vec![".nes".into()],
            checks: vec![DetectCheck {
                contains: Some(StringOrVec(vec!["CONTRA_INDEX_TEST".into()])),
                ..Default::default()
            }],
            ..Default::default()
        }],
    };
    let ext_idx = RomIndexFile {
        schema: rom_index::ROM_INDEX_SCHEMA,
        version: "99.0.0".into(),
        epoch: 1,
        rev: 99999,
        entries: vec![custom_entry],
    };
    let mut gz = GzEncoder::new(Vec::new(), Compression::default());
    gz.write_all(&serde_json::to_vec(&ext_idx).unwrap()).unwrap();
    fs::write(rt_dir.join(ROM_INDEX_SQFS_ENTRY), gz.finish().unwrap()).unwrap();

    let active_ext = load_active_rom_index(&lib);
    assert_eq!(active_ext.source, RomIndexSource::ExternalSquashFs);
    assert_eq!(active_ext.version(), "99.0.0");

    // Unused runtime GC must NEVER remove `io.gizlet.runtime-rom-index`.
    let removed_rts = lib.gc_runtimes();
    assert!(
        !removed_rts.iter().any(|id| id == ROM_INDEX_RUNTIME_ID),
        "system data runtime io.gizlet.runtime-rom-index must be exempt from GC"
    );
    assert!(rt_dir.is_dir());

    // 3. Pre-install legacy Store ROM shell with custom `icon.png` + save, plus a Port app untouched.
    let contra_dir = lib.apps_rw_dir().join("io.gizlet.nes.contra");
    fs::create_dir_all(&contra_dir).unwrap();
    fs::write(contra_dir.join("icon.png"), tiny_png).unwrap();
    fs::write(
        contra_dir.join("manifest.json"),
        serde_json::json!({
            "schema": 5,
            "kind": "app",
            "runtime": 1,
            "id": "io.gizlet.nes.contra",
            "name": "Contra Old",
            "version": "1.0.0",
            "category": "game",
            "platform": "nes",
            "target": apps::device_target(),
            "tier": "lite",
            "runner": "github.com/gizlet/runtime-old",
            "entry": "rom/game.nes",
            "icon": "icon.png",
            "assets": [{
                "name": "rom",
                "kind": "file",
                "mount": "rom/game.nes",
                "download": false,
                "required": true
            }]
        })
        .to_string(),
    )
    .unwrap();
    let contra_saves = lib.saves("io.gizlet.nes.contra");
    fs::create_dir_all(&contra_saves).unwrap();
    fs::write(contra_saves.join("game.srm"), b"PRECIOUS_USER_SAVE").unwrap();

    let port_dir = lib.apps_rw_dir().join("io.gizlet.port.stardew");
    fs::create_dir_all(&port_dir).unwrap();
    let port_manifest = serde_json::json!({
        "schema": 5,
        "kind": "app",
        "runtime": 1,
        "id": "io.gizlet.port.stardew",
        "name": "Stardew Valley",
        "version": "1.5.6",
        "category": "game",
        "platform": "port",
        "target": apps::device_target(),
        "tier": "lite",
        "entry": "bin/stardew",
        "assets": [{
            "name": "data",
            "kind": "dir",
            "mount": "gamedata",
            "download": false,
            "required": true
        }]
    })
    .to_string();
    fs::write(port_dir.join("manifest.json"), &port_manifest).unwrap();

    // 4. Scan + Match + Batch Materialize shells!
    let cancel = AtomicBool::new(false);
    let rules = active_ext.to_rules_cache();
    local_assets::refresh_volume_file_index(
        &base,
        std::slice::from_ref(&vol),
        &mounted,
        None,
        ScanMode::Fast,
        &cancel,
        &mut |_| {},
    )
    .unwrap();
    let mc = match_mounted_volume_and_save(&base, &rules, &vol, ScanMode::Fast, &cancel)
        .unwrap()
        .expect("match cache");
    assert!(mc.media_indexed, "local media must be indexed in the same pass");
    let media_entry = mc
        .local_media
        .get("roms/nes/contra.nes")
        .expect("Tianma/Pegasus manifest media discovered");
    assert_eq!(media_entry.cover_rel.as_deref(), Some("roms/nes/media/box2dfront/Contra.png"));
    assert_eq!(media_entry.video_rel.as_deref(), Some("roms/nes/media/video/Contra.mp4"));

    // Validate local cover & video guards.
    assert!(rom_media::open_validated_cover(&card_canon, &card_canon.join("roms/nes/media/box2dfront/Contra.png")).is_ok());
    assert!(rom_media::validate_local_video(&card_canon, &card_canon.join("roms/nes/media/video/Contra.mp4")).is_ok());
    fs::write(card_canon.join("roms/nes/fake.mp4"), b"NOT_A_VIDEO_FILE").unwrap();
    assert!(rom_media::validate_local_video(&card_canon, &card_canon.join("roms/nes/fake.mp4")).is_err());

    let mut progress_seen = false;
    let summary = materialize_rom_shells_batch(
        &base,
        &lib,
        &store,
        &rules,
        &mounted,
        &cancel,
        &mut |_| progress_seen = true,
    )
    .unwrap();
    assert!(progress_seen);
    assert_eq!(summary.refreshed, 1, "existing pure ROM shell refreshed by rom-index");

    let refreshed_contra = lib.get("io.gizlet.nes.contra").unwrap();
    assert_eq!(
        refreshed_contra.manifest.runner.as_deref(),
        Some("github.com/gizlet/runtime-rag")
    );
    assert_eq!(refreshed_contra.manifest.icon.as_deref(), Some("icon.png"));
    assert_eq!(fs::read(contra_dir.join("icon.png")).unwrap(), tiny_png);
    assert_eq!(fs::read(contra_saves.join("game.srm")).unwrap(), b"PRECIOUS_USER_SAVE");
    let origin = store.origin("io.gizlet.nes.contra").expect("origin recorded");
    assert!(origin.managed_by_rom_index);
    assert_eq!(origin.repo, "github.com/gizlet/nes-contra");
    assert_eq!(fs::read_to_string(port_dir.join("manifest.json")).unwrap(), port_manifest);

    // Second run is a zero-write no-op (`unchanged == 1`).
    let summary2 = materialize_rom_shells_batch(
        &base,
        &lib,
        &store,
        &rules,
        &mounted,
        &cancel,
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(summary2.unchanged, 1);
    assert_eq!(summary2.created, 0);
    assert_eq!(summary2.refreshed, 0);

    // Verify `Store::updates()` skips `managed_by_rom_index` shells (zero Store update queries!).
    let (_origin_u, api_url, requests, stop) = spawn_mock_api(|_| (200, r#"{"updates":[]}"#.into()));
    let net_store = Store::with_api(&lib, &api_url);
    let updates = net_store.updates(&lib).unwrap();
    assert!(updates.is_empty());
    assert!(
        requests.lock().unwrap().is_empty(),
        "Store::updates() must not query remote API when only managed_by_rom_index ROM shells exist"
    );
    drop(stop);

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn rom_index_batch_refreshes_and_cleans_renamed_tf1_shell_in_place_without_duplicates() {
    use gizlet_packages::rom_index::materialize_rom_shells_batch;
    use gizlet_packages::storage_v2::Tf1Volume;

    let base = temp_dir("rom-index-renamed-tf1");
    let prefix = base.join("data");
    let tf1_root = base.join("tf1");
    let card = base.join("tf2");
    fs::create_dir_all(tf1_root.join("apps/Contra")).unwrap();
    fs::create_dir_all(card.join("roms/nes")).unwrap();
    fs::write(card.join("roms/nes/Contra.nes"), b"NES\x1aRENAMED_TF1_TEST").unwrap();
    let tiny_png: &[u8] = &[
        0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a,
        0x00, 0x00, 0x00, 0x0d, b'I', b'H', b'D', b'R',
        0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x02,
        0x08, 0x02, 0x00, 0x00, 0x00, 0xfd, 0xd4, 0x9a, 0x73,
    ];
    let renamed_dir = tf1_root.join("apps/Contra");
    fs::write(renamed_dir.join("icon.png"), tiny_png).unwrap();
    fs::write(
        renamed_dir.join("manifest.json"),
        serde_json::json!({
            "schema": 5,
            "kind": "app",
            "runtime": 1,
            "id": "io.gizlet.nes.contra",
            "name": "Contra Old",
            "version": "1.0.0",
            "category": "game",
            "platform": "nes",
            "target": apps::device_target(),
            "tier": "lite",
            "runner": "github.com/gizlet/runtime-old",
            "entry": "rom/game.nes",
            "icon": "icon.png",
            "assets": [{
                "name": "rom",
                "kind": "file",
                "mount": "rom/game.nes",
                "download": false,
                "required": true
            }]
        })
        .to_string(),
    )
    .unwrap();

    let tf1 = Tf1Volume::new(tf1_root.clone(), tf1_root.clone(), "uuid:TF1-TEST", "TF1");
    let lib = Library::with_tf1(prefix.clone(), Some(tf1));
    let store = Store::new(&lib);
    let saves = lib.saves("io.gizlet.nes.contra");
    fs::create_dir_all(&saves).unwrap();
    fs::write(saves.join("game.srm"), b"KEEP_MY_SAVE").unwrap();

    let card_canon = fs::canonicalize(&card).unwrap();
    let vol = VolumeInfo {
        key: "uuid:TF2-RENAMED".into(),
        label: "TF2".into(),
        mount_root: card_canon.clone(),
    };
    let mounted = MountedVolumes::from_volumes(vec![vol.clone()]);
    let rules = RomRulesCache {
        schema: 1,
        epoch: 1,
        rev: 1,
        updated_at: "test".into(),
        entries: vec![RomRuleEntry {
            repo: "github.com/gizlet/nes-contra".into(),
            id: "io.gizlet.nes.contra".into(),
            platform: Some("nes".into()),
            name: "Contra".into(),
            names: BTreeMap::from([("zh-CN".into(), "魂斗罗".into())]),
            tags: vec!["action".into()],
            color: None,
            device_icon_url: None,
            runner: Some("github.com/gizlet/runtime-rag".into()),
            runner_id: None,
            runtimes: Vec::new(),
            args: vec!["--core".into(), "nestopia".into()],
            entry: Some("rom/game.nes".into()),
            can_direct_launch: true,
            asset: "rom".into(),
            kind: AssetKind::File,
            mount: "rom/game.nes".into(),
            required: true,
            download: false,
            generic: false,
            downloads: 0,
            fame: 0,
            detect: vec![DetectRule {
                extensions: vec![".nes".into()],
                checks: vec![DetectCheck {
                    contains: Some(StringOrVec(vec!["RENAMED_TF1_TEST".into()])),
                    ..Default::default()
                }],
                ..Default::default()
            }],
        }],
        shard_revs: BTreeMap::new(),
    };

    let cancel = AtomicBool::new(false);
    local_assets::refresh_volume_file_index(
        &prefix,
        std::slice::from_ref(&vol),
        &mounted,
        None,
        ScanMode::Fast,
        &cancel,
        &mut |_| {},
    )
    .unwrap();
    match_mounted_volume_and_save(&prefix, &rules, &vol, ScanMode::Fast, &cancel)
        .unwrap()
        .expect("match cache");

    // 1. Refresh happens IN PLACE inside `apps/Contra/`, preserving `icon.png` with zero duplicate dir.
    let summary = materialize_rom_shells_batch(
        &prefix,
        &lib,
        &store,
        &rules,
        &mounted,
        &cancel,
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(summary.refreshed, 1);
    assert_eq!(summary.created, 0);
    assert!(
        !tf1_root.join("apps/io.gizlet.nes.contra").exists(),
        "must NOT create duplicate canonical folder when user-renamed folder exists"
    );
    let refreshed = lib.get("io.gizlet.nes.contra").unwrap();
    assert_eq!(refreshed.dir, renamed_dir);
    assert_eq!(
        refreshed.manifest.runner.as_deref(),
        Some("github.com/gizlet/runtime-rag")
    );
    assert_eq!(refreshed.manifest.icon.as_deref(), Some("icon.png"));
    assert_eq!(fs::read(renamed_dir.join("icon.png")).unwrap(), tiny_png);

    // 2. If the storage card vanishes mid-indexing (hot-unplug), cleanup MUST NOT delete shells or icons!
    fs::remove_dir_all(&card_canon).unwrap();
    let ejected = materialize_rom_shells_batch(
        &prefix,
        &lib,
        &store,
        &rules,
        &mounted,
        &cancel,
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(ejected.cleaned, 0, "unmounted/ejected card must never trigger stale shell cleanup");
    assert!(renamed_dir.is_dir(), "renamed shell must survive card ejection");
    assert_eq!(fs::read(renamed_dir.join("icon.png")).unwrap(), tiny_png);

    // 3. Re-mounting the live card with the ROM actually deleted cleans `apps/Contra/` in place while keeping saves.
    fs::create_dir_all(card_canon.join("roms/nes")).unwrap();
    local_assets::refresh_volume_file_index(
        &prefix,
        std::slice::from_ref(&vol),
        &mounted,
        None,
        ScanMode::Fast,
        &cancel,
        &mut |_| {},
    )
    .unwrap();
    match_mounted_volume_and_save(&prefix, &rules, &vol, ScanMode::Fast, &cancel)
        .unwrap()
        .expect("empty match cache");
    let cleaned = materialize_rom_shells_batch(
        &prefix,
        &lib,
        &store,
        &rules,
        &mounted,
        &cancel,
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(cleaned.cleaned, 1);
    assert!(!renamed_dir.exists(), "renamed folder must be removed during cleanup");
    assert!(store.origin("io.gizlet.nes.contra").is_none());
    assert_eq!(fs::read(saves.join("game.srm")).unwrap(), b"KEEP_MY_SAVE");

    let _ = fs::remove_dir_all(&base);
}
