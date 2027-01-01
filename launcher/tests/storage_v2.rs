#![cfg(unix)]

use gizlet_base::users::resolve_tf1_shared_bind;
use gizlet_base::machine::BatteryLevel;
use gizlet_packages::apps::{self, AssetInput, AssetKind, AssetSource, Kind, Library, CHECKSUMS};
use gizlet_packages::local_assets::{
    self, file_index, AssetIndex, BindingMode, MountedVolumes, SlotBinding, VolumeInfo,
};
use gizlet_packages::permissions::{Mode, Permission};
use gizlet_packages::storage_v2::{
    align_up_256m, calculate_migration_p3_mib, finish_migrate_v2, format_migrate_req,
    native_app_needs_overlay, request_migrate_v2, take_migrate_done_summary, target_p3_mib,
    FinishMigrateOpts, MigrateRequestOpts, Tf1Volume, FIXED_HEAD_MIB, MIGRATE_LOG_FILE,
    MIGRATE_REQ_FILE, NATIVE_PAYLOAD_SQFS, P3_UUID, P4_LABEL_V2,
};
use gizlet_packages::store::{DroppedGzlError, Store};
use gizlet_session::host_broker::{call, code, mock::Mock, Ctx, Volume};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

fn temp_dir(name: &str) -> PathBuf {
    let n = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("gizlet-sv2-{name}-{}-{n}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// Minimal stored ZIP writer preserving Unix mode bits (matching `apps::tests::zip`).
fn build_zip(files: &[(&str, &[u8], u32)]) -> Vec<u8> {
    let (mut out, mut cd) = (Vec::new(), Vec::new());
    for (name, data, mode) in files {
        let offset = out.len() as u32;
        let mut crc_hasher = flate2::Crc::new();
        crc_hasher.update(data);
        let crc = crc_hasher.sum();
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(data);

        cd.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        cd.extend_from_slice(&[20, 3, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        cd.extend_from_slice(&crc.to_le_bytes());
        cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(name.len() as u16).to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&(mode << 16).to_le_bytes());
        cd.extend_from_slice(&offset.to_le_bytes());
        cd.extend_from_slice(name.as_bytes());
    }
    let cd_offset = out.len() as u32;
    let cd_len = cd.len() as u32;
    out.extend_from_slice(&cd);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(files.len() as u16).to_le_bytes());
    out.extend_from_slice(&(files.len() as u16).to_le_bytes());
    out.extend_from_slice(&cd_len.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

fn build_package_bytes(files: &[(&str, &[u8], u32)]) -> Vec<u8> {
    let mut all = files.to_vec();
    let sums: String = all
        .iter()
        .filter(|(n, _, _)| !n.ends_with('/'))
        .map(|(n, d, _)| format!("{}  {n}\n", sha256_hex(d)))
        .collect();
    all.push((CHECKSUMS, sums.as_bytes(), 0o100644));
    build_zip(&all)
}

fn write_native_gzl(
    dir: &Path,
    file_name: &str,
    id: &str,
    name: &str,
    version: &str,
    extra: &[(&str, &[u8], u32)],
) -> PathBuf {
    let mf = json!({
        "schema": 1,
        "id": id,
        "name": name,
        "version": version,
        "runtime": 1,
        "target": apps::device_target(),
        "tier": "lite",
        "entry": "bin/game",
        "icon": "icon.png"
    })
    .to_string();
    let mut files: Vec<(&str, &[u8], u32)> = vec![
        ("manifest.json", mf.as_bytes(), 0o100644),
        ("bin/game", b"#!/bin/sh\necho native\n", 0o100755),
        ("data/level1.txt", b"level-1-data", 0o100644),
        ("icon.png", b"\x89PNG\r\n\x1a\nfake-icon", 0o100644),
    ];
    files.extend_from_slice(extra);
    let bytes = build_package_bytes(&files);
    let path = dir.join(file_name);
    fs::write(&path, bytes).unwrap();
    path
}

fn write_gzla(
    dir: &Path,
    file_name: &str,
    id: &str,
    slot_name: &str,
    mount: &str,
    extra: &[(&str, &[u8], u32)],
) -> (PathBuf, Vec<u8>) {
    let meta = json!({
        "schema": 1,
        "id": id,
        "name": slot_name,
        "mount": mount
    })
    .to_string();
    let mut files: Vec<(&str, &[u8], u32)> = vec![(apps::ASSET_META, meta.as_bytes(), 0o100644)];
    files.extend_from_slice(extra);
    let bytes = build_package_bytes(&files);
    let path = dir.join(file_name);
    fs::write(&path, &bytes).unwrap();
    (path, bytes)
}

fn make_tf1_library(root: &Path) -> (Library, Tf1Volume) {
    let prefix = root.join("var_lib_gizlet");
    let tf1_root = root.join("media_tf1");
    fs::create_dir_all(tf1_root.join("apps")).unwrap();
    fs::create_dir_all(tf1_root.join("shared")).unwrap();
    let tf1 = Tf1Volume::new(tf1_root.clone(), tf1_root, "uuid:TF1-TEST-0001", P4_LABEL_V2);
    let lib = Library::with_tf1(prefix, Some(tf1.clone()));
    (lib, tf1)
}

// ── 1. Sizing Formulas ───────────────────────────────────────────────────────

#[test]
fn target_and_migration_p3_formulas_cover_all_card_sizes_and_edge_cases() {
    assert_eq!(align_up_256m(0), 0);
    assert_eq!(align_up_256m(1), 256);
    assert_eq!(align_up_256m(256), 256);
    assert_eq!(align_up_256m(257), 512);

    // 8 GiB (< 10 GiB) -> 1536 MiB
    assert_eq!(target_p3_mib(8u64 << 30), 1536);
    // 10 GiB .. < 24 GiB -> 2048 MiB
    assert_eq!(target_p3_mib(10u64 << 30), 2048);
    assert_eq!(target_p3_mib(16u64 << 30), 2048);
    // >= 24 GiB -> 4096 MiB
    assert_eq!(target_p3_mib(24u64 << 30), 4096);
    assert_eq!(target_p3_mib(32u64 << 30), 4096);
    assert_eq!(target_p3_mib(64u64 << 30), 4096);
    assert_eq!(target_p3_mib(128u64 << 30), 4096);

    // 32 GiB card, light usage: stays at target 4096 MiB
    let p32 = calculate_migration_p3_mib(32u64 << 30, 1400, 1600).unwrap();
    assert_eq!(p32.target_p3_mib, 4096);
    assert_eq!(p32.min_safe_mib, 2560);
    assert_eq!(p32.final_p3_mib, 4096);
    assert_eq!(p32.p4_mib, (32 * 1024) - FIXED_HEAD_MIB - 4096);

    // 64 GiB card, heavy usage (9000 MiB used): expands p3 safely above 4096 MiB
    let heavy = calculate_migration_p3_mib(64u64 << 30, 9000, 9100).unwrap();
    assert_eq!(heavy.min_safe_mib, align_up_256m(9000 + 1024));
    assert_eq!(heavy.final_p3_mib, 10240);
    assert!(heavy.p4_mib > 50_000);

    // Nearly full 8 GiB card leaves < 512 MiB for p4 -> rejected cleanly
    let err = calculate_migration_p3_mib(8u64 << 30, 6600, 6600).unwrap_err();
    assert!(err.contains("512 MiB"), "{err}");

    assert_eq!(
        format_migrate_req(2048),
        format!("version=1\ntarget_p3_mib=2048\nuuid={P3_UUID}\n")
    );
}

// ── 2. Native payload.sqfs Packing, Hosted .gzla Preservation & Clean TF1 ───

#[test]
fn native_app_install_packs_payload_sqfs_preserves_hosted_assets_and_keeps_tf1_clean() {
    let root = temp_dir("native-sqfs");
    let (lib, tf1) = make_tf1_library(&root);
    let src = root.join("src");
    fs::create_dir_all(&src).unwrap();

    // Build a Schema 4 native app with a hosted `.gzla` pack.
    let (gzla_path, gzla_bytes) = write_gzla(
        &src,
        "dev.example.native-assets-common.gzla",
        "dev.example.native",
        "common",
        "assets",
        &[("bgm/theme.ogg", b"ogg-audio-payload", 0o100644)],
    );
    let gzla_sha = sha256_hex(&gzla_bytes);
    let mf = json!({
        "schema": 4,
        "kind": "app",
        "id": "dev.example.native",
        "name": "Native Game",
        "version": "1.0.0",
        "runtime": 1,
        "target": apps::device_target(),
        "tier": "lite",
        "entry": "bin/game",
        "icon": "icon.png",
        "assets": [{
            "name": "common",
            "mount": "assets",
            "size": gzla_bytes.len() as u64,
            "sha256": gzla_sha
        }]
    })
    .to_string();
    let gzl_bytes = build_package_bytes(&[
        ("manifest.json", mf.as_bytes(), 0o100644),
        ("bin/game", b"#!/bin/sh\necho hi\n", 0o100755),
        ("icon.png", b"png-icon-bytes", 0o100644),
    ]);
    let gzl_path = src.join("dev.example.native.gzl");
    fs::write(&gzl_path, gzl_bytes).unwrap();

    let installed = lib
        .install_with_assets(
            &gzl_path,
            &[AssetInput {
                name: "common".into(),
                mount: "assets".into(),
                size: gzla_bytes.len() as u64,
                sha256: gzla_sha.clone(),
                source: AssetSource::File(gzla_path),
            }],
        )
        .unwrap();

    let app_dir = tf1.apps_public_dir().join("dev.example.native");
    assert_eq!(installed.dir, app_dir);
    assert_eq!(installed.volume_key, "uuid:TF1-TEST-0001");
    assert_eq!(installed.volume_label, P4_LABEL_V2);

    // payload.sqfs exists and has SquashFS magic header (`hsqs`).
    let sqfs = app_dir.join(NATIVE_PAYLOAD_SQFS);
    assert!(sqfs.is_file(), "native app on TF1 must be packed into payload.sqfs");
    let header = fs::read(&sqfs).unwrap();
    assert!(header.len() >= 4 && &header[..4] == b"hsqs", "expected SquashFS magic");

    // Root metadata & hosted .gzla files stay readable at app dir root.
    assert!(app_dir.join("manifest.json").is_file());
    assert!(app_dir.join("icon.png").is_file());
    assert!(app_dir.join(".gizlet/assets/common.CHECKSUMS").is_file());
    assert_eq!(fs::read(app_dir.join("assets/bgm/theme.ogg")).unwrap(), b"ogg-audio-payload");
    assert!(native_app_needs_overlay(&app_dir), "hosted assets/ requires unified RO view");

    // Reusing hosted asset pack works against TF1 installation.
    assert!(lib.can_reuse_asset(
        "dev.example.native",
        Kind::App,
        "common",
        "assets",
        gzla_bytes.len() as u64,
        &gzla_sha,
    ));

    // Zero hidden lock files inside TF1 `apps/` (locks stay on ext4 `legacy_apps_dir`).
    let tf1_entries: Vec<String> = fs::read_dir(tf1.apps_public_dir())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(tf1_entries, vec!["dev.example.native"]);
    assert!(lib.apps_lock_dir().join(".lock").is_file());

    // Shared data helper reports size and removes cleanly.
    let shared_dir = lib.shared_rw("dev.example.native");
    fs::create_dir_all(&shared_dir).unwrap();
    fs::write(shared_dir.join("dlc.bin"), vec![42u8; 4096]).unwrap();
    assert!(lib.has_shared_data("dev.example.native"));
    assert_eq!(lib.shared_data_size("dev.example.native"), 4096);
    lib.remove_shared_data("dev.example.native").unwrap();
    assert!(!lib.has_shared_data("dev.example.native"));
    assert_eq!(lib.shared_data_size("dev.example.native"), 0);

    let _ = fs::remove_dir_all(&root);
}

// ── 3. Per-Volume Index, Renamed Dirs, Dedup, Store Replace & Origins Reconcile

#[test]
fn per_volume_index_renamed_dirs_dedup_update_and_origins_reconciliation() {
    let root = temp_dir("renamed-index");
    let (lib, tf1) = make_tf1_library(&root);
    let src = root.join("src");
    fs::create_dir_all(&src).unwrap();

    let v1 = write_native_gzl(&src, "contra-1.gzl", "dev.example.contra", "Contra", "1.0.0", &[]);
    lib.install(&v1).unwrap();

    // Seed an imported user-asset inside the app + a profile save + a Store origins.json record.
    let ua_file = tf1
        .apps_rw_dir()
        .join("dev.example.contra/.gizlet/user-assets/roms/stage1.bin");
    fs::create_dir_all(ua_file.parent().unwrap()).unwrap();
    fs::write(&ua_file, b"user-rom-bytes").unwrap();

    let save_file = lib.saves("dev.example.contra").join("slot1.sav");
    fs::create_dir_all(save_file.parent().unwrap()).unwrap();
    fs::write(&save_file, b"important-save").unwrap();

    // Also create a fake service so we prove origins reconciliation preserves services.
    let svc_dir = lib.services_dir().join("dev.example.svc");
    fs::create_dir_all(&svc_dir).unwrap();
    let origins_path = lib.device_dir().join("store/origins.json");
    fs::create_dir_all(origins_path.parent().unwrap()).unwrap();
    fs::write(
        &origins_path,
        serde_json::to_vec_pretty(&json!({
            "dev.example.contra": {
                "repo": "gizlet/contra",
                "version": "1.0.0",
                "tag": "v1.0.0",
                "sha256": "0000000000000000000000000000000000000000000000000000000000000000",
                "channel": "stable"
            },
            "dev.example.svc": {
                "repo": "gizlet/svc",
                "version": "1.0.0",
                "tag": "v1.0.0",
                "sha256": "1111111111111111111111111111111111111111111111111111111111111111",
                "channel": "stable"
            }
        }))
        .unwrap(),
    )
    .unwrap();

    // Scan builds per-volume cache file `library-vol-<hash16>.json`.
    let scanned = lib.scan();
    assert_eq!(scanned.len(), 1);
    let idx_path = lib.library_index_path();
    assert!(
        idx_path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("library-vol-"),
        "expected per-volume index filename, got {}",
        idx_path.display()
    );
    assert!(idx_path.is_file());

    // User renames `apps/dev.example.contra` -> `apps/魂斗罗` on PC!
    let renamed = tf1.apps_rw_dir().join("魂斗罗");
    fs::rename(tf1.apps_rw_dir().join("dev.example.contra"), &renamed).unwrap();
    let after_rename = lib.scan();
    assert_eq!(after_rename.len(), 1);
    assert_eq!(after_rename[0].id(), "dev.example.contra");
    assert_eq!(after_rename[0].dir, renamed);
    assert_eq!(lib.get("dev.example.contra").unwrap().dir, renamed);

    // User duplicates folder `apps/魂斗罗` -> `apps/魂斗罗备份` with identical manifest.id:
    // Library rejects duplicate and returns only 1 entry.
    let dup = tf1.apps_rw_dir().join("魂斗罗备份");
    fs::create_dir_all(&dup).unwrap();
    fs::copy(renamed.join("manifest.json"), dup.join("manifest.json")).unwrap();
    let deduped = lib.scan();
    assert_eq!(deduped.len(), 1, "duplicate manifest.id on same volume must be rejected");

    // Store updates `dev.example.contra` to v2.0.0:
    // MUST atomically land at canonical `apps/dev.example.contra/`, remove ALL old renamed
    // folders so zero duplicates remain, and preserve `.gizlet/user-assets/`.
    let v2 = write_native_gzl(&src, "contra-2.gzl", "dev.example.contra", "Contra", "2.0.0", &[]);
    let updated = lib.install(&v2).unwrap();
    assert_eq!(updated.manifest.version, "2.0.0");
    assert_eq!(updated.dir, tf1.apps_public_dir().join("dev.example.contra"));
    assert!(!renamed.exists(), "old renamed dir must be removed after canonical update");
    assert!(!dup.exists(), "duplicate renamed dir must be removed after canonical update");
    assert_eq!(
        fs::read(
            tf1.apps_public_dir()
                .join("dev.example.contra/.gizlet/user-assets/roms/stage1.bin")
        )
        .unwrap(),
        b"user-rom-bytes",
        ".gizlet/user-assets must survive Store update"
    );
    assert_eq!(lib.scan().len(), 1);

    // User deletes app folder directly from PC:
    // Next `scan()` auto-reconciles `origins.json` for the deleted app, while keeping
    // the service's origin AND keeping profile saves untouched!
    fs::remove_dir_all(tf1.apps_rw_dir().join("dev.example.contra")).unwrap();
    assert!(lib.scan().is_empty());
    let origins = Store::new(&lib).origins();
    assert!(
        !origins.contains_key("dev.example.contra"),
        "stale app origin must be pruned on external delete"
    );
    assert!(
        origins.contains_key("dev.example.svc"),
        "service origin must never be pruned by app scan"
    );
    assert_eq!(
        fs::read(&save_file).unwrap(),
        b"important-save",
        "profile saves must be preserved when app dir is deleted externally"
    );

    let _ = fs::remove_dir_all(&root);
}

// ── 4. Direct .gzl Drop Discovery, First-Launch Unpack & Offline Runtime Gate

#[test]
fn direct_gzl_drop_discovery_unpack_with_sibling_gzla_and_offline_runtime_preservation() {
    let root = temp_dir("gzl-drop");
    let (lib, tf1) = make_tf1_library(&root);

    // 4a. Drop a Schema 4 native `.gzl` with an arbitrary filename + sibling `.gzla`.
    let (gzla_path, gzla_bytes) = write_gzla(
        &tf1.apps_rw_dir(),
        "dev.example.dropgame-assets-pak.gzla",
        "dev.example.dropgame",
        "pak",
        "assets",
        &[("maps/world1.dat", b"world1", 0o100644)],
    );
    let gzla_sha = sha256_hex(&gzla_bytes);
    let mf = json!({
        "schema": 4,
        "kind": "app",
        "id": "dev.example.dropgame",
        "name": "Dropped Game",
        "version": "1.2.3",
        "runtime": 1,
        "target": apps::device_target(),
        "tier": "lite",
        "entry": "bin/game",
        "icon": "icon.png",
        "assets": [{
            "name": "pak",
            "mount": "assets",
            "size": gzla_bytes.len() as u64,
            "sha256": gzla_sha
        }]
    })
    .to_string();
    let dropped_gzl = tf1.apps_rw_dir().join("Cool Custom Name.gzl");
    fs::write(
        &dropped_gzl,
        build_package_bytes(&[
            ("manifest.json", mf.as_bytes(), 0o100644),
            ("bin/game", b"#!/bin/sh\necho dropped\n", 0o100755),
            ("icon.png", b"\x89PNG\r\n\x1a\ndropped-icon", 0o100644),
        ]),
    )
    .unwrap();

    // Incremental scan discovers it immediately & extracts icon into per-volume icon cache!
    let scanned = lib.scan();
    assert_eq!(scanned.len(), 1);
    assert_eq!(scanned[0].id(), "dev.example.dropgame");
    assert_eq!(scanned[0].pending_gzl.as_deref(), Some(dropped_gzl.as_path()));
    let cached_icon = scanned[0].icon_path.as_ref().expect("icon extracted to cache");
    assert!(cached_icon.is_file());
    assert_eq!(fs::read(cached_icon).unwrap(), b"\x89PNG\r\n\x1a\ndropped-icon");

    // First launch unpacks in-place to canonical `apps/<id>/` with `payload.sqfs` and hosted assets,
    // and removes source `.gzl` + sibling `.gzla` ONLY after verified success!
    let unpacked = Store::new(&lib)
        .unpack_dropped_gzl(&lib, "dev.example.dropgame")
        .unwrap();
    assert!(!unpacked.is_pending_gzl());
    assert_eq!(unpacked.dir, tf1.apps_public_dir().join("dev.example.dropgame"));
    assert!(unpacked.dir.join(NATIVE_PAYLOAD_SQFS).is_file());
    assert_eq!(fs::read(unpacked.dir.join("assets/maps/world1.dat")).unwrap(), b"world1");
    assert!(!dropped_gzl.exists(), "source .gzl must be removed after verified unpack");
    assert!(!gzla_path.exists(), "consumed sibling .gzla must be removed after verified unpack");

    // 4b. Drop a Schema 3 app requiring a missing runtime (non-repo ID / offline):
    // unpack MUST return `MissingRuntimeOffline` and KEEP the source `.gzl` untouched!
    let rt_mf = json!({
        "schema": 3,
        "kind": "app",
        "id": "dev.example.needrt",
        "name": "Needs Runtime",
        "version": "1.0.0",
        "target": apps::device_target(),
        "tier": "lite",
        "runner": "dev.example.missing-runner",
        "payload": "payload.squashfs",
        "entry": "game.sh"
    })
    .to_string();
    let offline_gzl = tf1.apps_rw_dir().join("OfflineApp.gzl");
    fs::write(
        &offline_gzl,
        build_package_bytes(&[
            ("manifest.json", rt_mf.as_bytes(), 0o100644),
            ("payload.squashfs", b"fake-sqfs-bytes", 0o100644),
        ]),
    )
    .unwrap();

    let scanned2 = lib.scan();
    assert!(scanned2.iter().any(|a| a.id() == "dev.example.needrt" && a.is_pending_gzl()));

    let err = Store::new(&lib)
        .unpack_dropped_gzl(&lib, "dev.example.needrt")
        .unwrap_err();
    match err {
        DroppedGzlError::MissingRuntimeOffline { runtimes, .. } => {
            assert_eq!(runtimes, vec!["dev.example.missing-runner"]);
        }
        other => panic!("expected MissingRuntimeOffline, got {other:?}"),
    }
    assert!(
        offline_gzl.is_file(),
        "source .gzl must stay untouched when required runtimes are missing offline"
    );
    assert!(
        !tf1.apps_rw_dir().join("dev.example.needrt").exists(),
        "failed unpack must not leave partial app dir"
    );

    let _ = fs::remove_dir_all(&root);
}

// ── 5. host_broker fs.external TF1 RW Routing & apps/ Write Protection ──────

#[test]
fn host_broker_fs_external_routes_tf1_writes_to_rw_mount_and_blocks_apps_dir() {
    let root = temp_dir("broker-tf1");
    let tf1_pub = root.join("tf1_public_ro");
    let tf1_rw = root.join("tf1_private_rw");
    fs::create_dir_all(tf1_pub.join("apps/dev.example.demo")).unwrap();
    fs::create_dir_all(tf1_rw.join("apps/dev.example.demo")).unwrap();
    fs::create_dir_all(tf1_rw.join("Roms")).unwrap();
    fs::write(tf1_rw.join("Roms/game.nes"), b"NES-ROM").unwrap();
    fs::write(tf1_rw.join("apps/dev.example.demo/manifest.json"), b"{}").unwrap();
    fs::create_dir_all(root.join("home")).unwrap();
    fs::create_dir_all(root.join("saves")).unwrap();

    let tf1_vol = Volume {
        id: "tf1".into(),
        mount: tf1_pub.clone(),
        rw_mount: Some(tf1_rw.clone()),
        protected_dirs: vec!["apps".into(), "shared".into()],
        read_only: false,
    };
    let tf2_root = root.join("tf2");
    let usb_root = root.join("usb-sda1");
    fs::create_dir_all(tf2_root.join("Roms")).unwrap();
    fs::write(tf2_root.join("Roms/tf2.gba"), b"GBA-ON-TF2").unwrap();
    fs::create_dir_all(usb_root.join("Drop")).unwrap();
    fs::write(usb_root.join("Drop/usb.sfc"), b"SNES-ON-USB").unwrap();
    let tf2_vol = Volume::new("tf2", tf2_root.clone());
    let home_vol = Volume::new("home", root.join("home"));
    let usb_vol = Volume::read_only("usb-sda1", usb_root.clone());
    let backend = Mock::new(
        Vec::new(),
        vec![tf1_vol, tf2_vol, home_vol, usb_vol],
        root.join("home"),
        root.join("saves"),
    );
    let ctx = Ctx {
        app_id: "io.gizlet.files".into(),
        mode: Mode::App,
        args: Vec::new(),
        desktop_session: None,
        kids: false,
        profile_id: "0123456789abcdef".into(),
        profile_dir: root.join("profile"),
        lang: "en".into(),
        effective: [Permission::FsExternal].into(),
        without_kids: [Permission::FsExternal].into(),
    };

    // Volume list exposes `tf1` with public mount path and accurate read_only flags.
    let vols = call(&ctx, &backend, "fs.external.volumes", &json!({})).unwrap();
    assert_eq!(vols["volumes"][0]["id"], "tf1");
    assert_eq!(vols["volumes"][0]["mount"], tf1_pub.to_string_lossy().as_ref());
    assert_eq!(vols["volumes"][0]["read_only"], false);
    assert_eq!(vols["volumes"][3]["id"], "usb-sda1");
    assert_eq!(vols["volumes"][3]["read_only"], true);

    // Free space writes succeed and land on `tf1_rw` (NOT `tf1_pub`).
    call(&ctx, &backend, "fs.external.mkdir", &json!({ "volume": "tf1", "path": "Roms/GBA" })).unwrap();
    assert!(tf1_rw.join("Roms/GBA").is_dir());
    assert!(!tf1_pub.join("Roms/GBA").exists());

    call(
        &ctx,
        &backend,
        "fs.external.copy",
        &json!({ "volume": "tf1", "from": "Roms/game.nes", "to": "Roms/GBA/game.nes" }),
    )
    .unwrap();
    assert_eq!(fs::read(tf1_rw.join("Roms/GBA/game.nes")).unwrap(), b"NES-ROM");

    call(
        &ctx,
        &backend,
        "fs.external.rm",
        &json!({ "volume": "tf1", "path": "Roms/GBA/game.nes" }),
    )
    .unwrap();
    assert!(!tf1_rw.join("Roms/GBA/game.nes").exists());

    // Any write/delete/rename touching top-level `apps/` or `shared/` (or case/dot aliases) is DENIED!
    for (method, params) in [
        ("fs.external.mkdir", json!({ "volume": "tf1", "path": "apps/evil" })),
        ("fs.external.mkdir", json!({ "volume": "tf1", "path": "Apps/evil" })),
        ("fs.external.rm", json!({ "volume": "tf1", "path": "apps/dev.example.demo", "recursive": true })),
        ("fs.external.copy", json!({ "volume": "tf1", "from": "Roms/game.nes", "to": "apps/evil.nes" })),
        ("fs.external.move", json!({ "volume": "tf1", "from": "Roms/game.nes", "to": "apps/evil.nes" })),
        ("fs.external.move", json!({ "volume": "tf1", "from": "apps/dev.example.demo", "to": "Roms/stolen" })),
        // exFAT/FAT trailing-period and trailing-whitespace aliases must also be blocked.
        ("fs.external.mkdir", json!({ "volume": "tf1", "path": "apps./evil" })),
        ("fs.external.mkdir", json!({ "volume": "tf1", "path": "Apps../evil" })),
        ("fs.external.mkdir", json!({ "volume": "tf1", "path": "apps . /evil" })),
        ("fs.external.rm", json!({ "volume": "tf1", "path": "apps./dev.example.demo", "recursive": true })),
        ("fs.external.rm", json!({ "volume": "tf1", "path": "APPS.", "recursive": true })),
        ("fs.external.copy", json!({ "volume": "tf1", "from": "Roms/game.nes", "to": "apps./evil.nes" })),
        ("fs.external.move", json!({ "volume": "tf1", "from": "Roms/game.nes", "to": "apps../evil.nes" })),
        ("fs.external.move", json!({ "volume": "tf1", "from": "apps./dev.example.demo", "to": "Roms/stolen" })),
        // `shared/` on TF1 is also protected against `fs.external` mutations.
        ("fs.external.mkdir", json!({ "volume": "tf1", "path": "shared/evil" })),
        ("fs.external.mkdir", json!({ "volume": "tf1", "path": "Shared./evil" })),
        ("fs.external.rm", json!({ "volume": "tf1", "path": "shared/launcher", "recursive": true })),
        ("fs.external.copy", json!({ "volume": "tf1", "from": "Roms/game.nes", "to": "shared/evil.nes" })),
        ("fs.external.move", json!({ "volume": "tf1", "from": "shared/other", "to": "Roms/stolen" })),
        // Cross-volume mutations targeting or moving out of TF1 protected dirs are equally DENIED.
        ("fs.external.copy", json!({ "volume": "tf2", "to_volume": "tf1", "from": "Roms/tf2.gba", "to": "apps/evil.gba" })),
        ("fs.external.copy", json!({ "volume": "tf2", "to_volume": "tf1", "from": "Roms/tf2.gba", "to": "Apps./evil.gba" })),
        ("fs.external.move", json!({ "volume": "tf2", "to_volume": "tf1", "from": "Roms/tf2.gba", "to": "shared/evil.gba" })),
        ("fs.external.move", json!({ "volume": "tf1", "to_volume": "tf2", "from": "apps/dev.example.demo", "to": "Roms/stolen" })),
        ("fs.external.move", json!({ "volume": "tf1", "to_volume": "home", "from": "apps./dev.example.demo", "to": "stolen" })),
        ("fs.external.move", json!({ "volume": "tf1", "to_volume": "tf2", "from": "shared/other", "to": "Roms/stolen" })),
        ("fs.external.copy", json!({ "volume": "usb-sda1", "to_volume": "tf1", "from": "Drop/usb.sfc", "to": "Shared./evil.sfc" })),
    ] {
        let err = call(&ctx, &backend, method, &params)
            .expect_err(&format!("{method} {params} must be blocked"));
        assert_eq!(err.code, code::PERMISSION_DENIED, "{method} {params}: {err:?}");
    }

    // Cross-volume TF1 <-> TF2 <-> home and read-only USB -> TF1 route TF1 mutations to `tf1_rw`.
    call(
        &ctx,
        &backend,
        "fs.external.copy",
        &json!({ "volume": "tf1", "to_volume": "tf2", "from": "Roms/game.nes", "to": "Roms/from-tf1.nes" }),
    )
    .unwrap();
    assert_eq!(fs::read(tf2_root.join("Roms/from-tf1.nes")).unwrap(), b"NES-ROM");
    assert!(tf1_rw.join("Roms/game.nes").is_file());

    call(
        &ctx,
        &backend,
        "fs.external.move",
        &json!({ "volume": "tf2", "to_volume": "tf1", "from": "Roms/tf2.gba", "to": "Roms/GBA/tf2.gba" }),
    )
    .unwrap();
    assert_eq!(fs::read(tf1_rw.join("Roms/GBA/tf2.gba")).unwrap(), b"GBA-ON-TF2");
    assert!(!tf1_pub.join("Roms/GBA/tf2.gba").exists());
    assert!(!tf2_root.join("Roms/tf2.gba").exists());

    call(
        &ctx,
        &backend,
        "fs.external.copy",
        &json!({ "volume": "usb-sda1", "to_volume": "tf1", "from": "Drop/usb.sfc", "to": "Roms/usb.sfc" }),
    )
    .unwrap();
    assert_eq!(fs::read(tf1_rw.join("Roms/usb.sfc")).unwrap(), b"SNES-ON-USB");
    assert!(usb_root.join("Drop/usb.sfc").is_file());

    call(
        &ctx,
        &backend,
        "fs.external.move",
        &json!({ "volume": "tf1", "to_volume": "home", "from": "Roms/usb.sfc", "to": "usb.sfc" }),
    )
    .unwrap();
    assert_eq!(fs::read(root.join("home/usb.sfc")).unwrap(), b"SNES-ON-USB");
    assert!(!tf1_rw.join("Roms/usb.sfc").exists());

    // `home` volume is manageable via `fs.external` (and blocked in kids mode).
    call(&ctx, &backend, "fs.external.mkdir", &json!({ "volume": "home", "path": "Music" })).unwrap();
    assert!(root.join("home/Music").is_dir());
    let kids_ctx = Ctx {
        kids: true,
        effective: Default::default(),
        ..ctx.clone()
    };
    let err = call(&kids_ctx, &backend, "fs.external.mkdir", &json!({ "volume": "home", "path": "KidsDenied" })).unwrap_err();
    assert_eq!(err.code, code::KIDS_MODE_BLOCKED);

    // Per-app TF1 sandbox helper validates exact own shared dir only.
    assert!(resolve_tf1_shared_bind(
        "dev.example.demo",
        Path::new("/media/tf1/shared/dev.example.demo"),
        Path::new("/media/tf1"),
        Path::new("/run/gizlet/tf1-rw/mnt"),
    )
    .is_some());
    assert!(resolve_tf1_shared_bind(
        "dev.example.demo",
        Path::new("/media/tf1/shared/dev.example.other"),
        Path::new("/media/tf1"),
        Path::new("/run/gizlet/tf1-rw/mnt"),
    )
    .is_none());

    let _ = fs::remove_dir_all(&root);
}

// ── 6. local_assets TF1 Indexing, apps/shared Skip & Prompt Suppression ─────

#[test]
fn local_assets_indexes_tf1_skips_apps_and_shared_and_never_prompts_as_new_card() {
    let root = temp_dir("local-assets-tf1");
    let prefix = root.join("prefix");
    let tf1_dir = root.join("tf1_vol");
    let tf2_dir = root.join("tf2_vol");
    fs::create_dir_all(tf1_dir.join("apps/dev.example.game")).unwrap();
    fs::create_dir_all(tf1_dir.join("Shared/dev.example.game")).unwrap();
    fs::create_dir_all(tf1_dir.join("Roms/nes")).unwrap();
    fs::create_dir_all(tf1_dir.join("Roms/apps")).unwrap();
    fs::create_dir_all(tf2_dir.join("apps")).unwrap();

    fs::write(tf1_dir.join("apps/dev.example.game/should-skip.nes"), b"skip1").unwrap();
    fs::write(tf1_dir.join("Shared/dev.example.game/should-skip.nes"), b"skip2").unwrap();
    fs::write(tf1_dir.join("Roms/nes/contra.nes"), b"keep1").unwrap();
    fs::write(tf1_dir.join("Roms/apps/nested.nes"), b"keep2").unwrap();
    fs::write(tf2_dir.join("apps/tf2-ok.nes"), b"keep-tf2").unwrap();

    let tf1_info = VolumeInfo {
        key: "uuid:TF1-AAAA".into(),
        label: P4_LABEL_V2.into(),
        mount_root: tf1_dir.clone(),
    };
    let tf2_info = VolumeInfo {
        key: "uuid:TF2-BBBB".into(),
        label: "MY_TF2".into(),
        mount_root: tf2_dir.clone(),
    };

    // 1. TF1 public root is included in default scan roots, while arbitrary directories that
    //    merely share the `GIZLETDATA` label (such as legacy 3-part `/var/lib/gizlet`, `/home`,
    //    `/run/gizlet/profile`, or 4-part `/run/gizlet/tf1-rw/mnt`) are NEVER included.
    let fake_legacy_var = root.join("var_lib_gizlet");
    fs::create_dir_all(&fake_legacy_var).unwrap();
    let legacy_p3 = VolumeInfo {
        key: "uuid:LEGACY-P3".into(),
        label: P4_LABEL_V2.into(),
        mount_root: fake_legacy_var.clone(),
    };
    let private_rw = VolumeInfo {
        key: tf1_info.key.clone(),
        label: P4_LABEL_V2.into(),
        mount_root: PathBuf::from(gizlet_packages::storage_v2::TF1_RW_ROOT),
    };
    let mounted = MountedVolumes::from_volumes(vec![
        private_rw,
        legacy_p3,
        tf1_info.clone(),
        tf2_info.clone(),
    ]);
    let roots = mounted.default_scan_roots_with_tf1(&prefix, Some(&tf1_dir));
    assert!(roots.contains(&tf1_dir), "TF1 public root must be included in default scan roots: {roots:?}");
    assert!(
        !roots.contains(&fake_legacy_var),
        "non-TF1 mounts labeled GIZLETDATA must never be scanned by default: {roots:?}"
    );
    assert!(
        !roots.iter().any(|r| local_assets::is_forbidden_path(r, true)),
        "default scan roots must never include protected directories: {roots:?}"
    );
    assert_eq!(
        mounted.default_scan_roots_with_tf1(&prefix, None)
            .into_iter()
            .filter(|r| r == &fake_legacy_var || r == &tf1_dir)
            .collect::<Vec<_>>(),
        Vec::<PathBuf>::new(),
        "3-partition cards without TF1 must not pick up GIZLETDATA p3 mounts"
    );

    // 2. Internal TF1 (`GIZLETDATA` or `/media/tf1`) NEVER triggers the "new external card" prompt,
    //    while external TF2 STILL triggers it!
    let empty_index = AssetIndex::default();
    let dismissed = BTreeSet::new();
    assert_eq!(
        MountedVolumes::unindexed_promptable_volume_in(vec![tf1_info.clone()], &empty_index, &dismissed),
        None,
        "internal TF1 must never trigger new external card prompt"
    );
    let tf1_by_path = VolumeInfo {
        key: "uuid:TF1-PATH".into(),
        label: "SOME_LABEL".into(),
        mount_root: PathBuf::from("/media/tf1"),
    };
    assert_eq!(
        MountedVolumes::unindexed_promptable_volume_in(vec![tf1_by_path], &empty_index, &dismissed),
        None,
        "/media/tf1 mount root must never trigger new external card prompt"
    );
    let prompted = MountedVolumes::unindexed_promptable_volume_in(
        vec![tf1_info.clone(), tf2_info.clone()],
        &empty_index,
        &dismissed,
    );
    assert_eq!(prompted.as_ref().map(|v| v.key.as_str()), Some("uuid:TF2-BBBB"));

    // 3. Indexing TF1 skips top-level `apps/` and `Shared/` while keeping `Roms/nes/` AND `Roms/apps/`.
    let cancel = AtomicBool::new(false);
    let tf1_idx = file_index::build_volume_file_index_with_control(
        std::slice::from_ref(&tf1_dir),
        &tf1_info,
        &cancel,
        &mut |_| {},
    )
    .unwrap();
    let tf1_files: Vec<&str> = tf1_idx.files.iter().map(|f| f.p.as_str()).collect();
    assert!(tf1_files.contains(&"Roms/nes/contra.nes"), "{tf1_files:?}");
    assert!(tf1_files.contains(&"Roms/apps/nested.nes"), "deeper apps/ dir must still be scanned: {tf1_files:?}");
    assert!(!tf1_files.iter().any(|p| p.contains("should-skip")), "top-level apps/ and shared/ must be skipped: {tf1_files:?}");

    // 4. Indexing TF2 does NOT skip `/media/tf2/apps/`.
    let tf2_idx = file_index::build_volume_file_index_with_control(
        std::slice::from_ref(&tf2_dir),
        &tf2_info,
        &cancel,
        &mut |_| {},
    )
    .unwrap();
    let tf2_files: Vec<&str> = tf2_idx.files.iter().map(|f| f.p.as_str()).collect();
    assert_eq!(tf2_files, vec!["apps/tf2-ok.nes"]);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn mountinfo_excludes_tf1_private_rw_and_prefers_public_mount_for_scanning() {
    let root = temp_dir("mountinfo-tf1-rw");
    let prefix = root.join("prefix");
    let tf1_dir = root.join("tf1_public");
    let tf2_dir = root.join("tf2_card");
    fs::create_dir_all(tf1_dir.join("Roms")).unwrap();
    fs::create_dir_all(tf2_dir.join("Roms")).unwrap();
    fs::write(tf1_dir.join("Roms/tf1.nes"), b"NES\x1a").unwrap();
    fs::write(tf2_dir.join("Roms/tf2.nes"), b"NES\x1a").unwrap();

    // Realistic 4-partition Storage V2 `/proc/self/mountinfo` where `/run/gizlet/tf1-rw/mnt`
    // is mounted BEFORE its read-only bind mount at `/media/tf1`.
    let mountinfo = "\
20 1 179:2 / / ro,relatime - squashfs /dev/mmcblk0p2 ro\n\
29 1 179:3 / /var/lib/gizlet rw,relatime - ext4 /dev/mmcblk0p3 rw\n\
30 25 179:3 /profiles/p1 /run/gizlet/profile rw,relatime - ext4 /dev/mmcblk0p3 rw\n\
31 1 179:3 /profiles/p1/home /home rw,relatime - ext4 /dev/mmcblk0p3 rw\n\
32 25 179:4 / /run/gizlet/tf1-rw/mnt rw,nosuid,nodev,noexec,noatime - exfat /dev/mmcblk0p4 rw\n\
33 26 179:4 / /media/tf1 ro,nosuid,nodev,noexec,noatime - exfat /dev/mmcblk0p4 rw\n\
34 26 179:65 / /media/tf2 rw,nosuid,nodev,noexec,noatime - exfat /dev/mmcblk1p1 rw\n";

    let volumes = local_assets::parse_linux_mountinfo(
        mountinfo,
        |src| match src {
            "/dev/mmcblk0p3" => Some("P3-VAR-3333".into()),
            "/dev/mmcblk0p4" => Some("TF1-DATA-4444".into()),
            "/dev/mmcblk1p1" => Some("TF2-CARD-5555".into()),
            _ => None,
        },
        |src| match src {
            "/dev/mmcblk0p3" => Some("GIZLETVAR".into()),
            "/dev/mmcblk0p4" => Some(P4_LABEL_V2.into()),
            "/dev/mmcblk1p1" => Some("GAMES_TF2".into()),
            _ => None,
        },
    );
    assert!(
        !volumes
            .iter()
            .any(|v| v.mount_root == Path::new(gizlet_packages::storage_v2::TF1_RW_ROOT)),
        "root-private /run/gizlet/tf1-rw/mnt must never be exposed in MountedVolumes: {volumes:?}"
    );
    let parsed_mounted = MountedVolumes::from_volumes(volumes);
    assert_eq!(
        parsed_mounted.find_volume("uuid:TF1-DATA-4444").map(|v| v.mount_root.as_path()),
        Some(Path::new("/media/tf1")),
        "TF1 volume lookup must resolve to public /media/tf1"
    );
    assert_eq!(
        parsed_mounted.find_volume("uuid:TF2-CARD-5555").map(|v| v.mount_root.as_path()),
        Some(Path::new("/media/tf2"))
    );

    // Defense in depth: even when a forbidden mount precedes the public mount in `MountedVolumes`,
    // `find_volume`, `filter_rematchable_roots`, and `unindexed_promptable_volume_in` never pick it.
    let rw_dup = VolumeInfo {
        key: "uuid:TF1-DATA-4444".into(),
        label: P4_LABEL_V2.into(),
        mount_root: PathBuf::from(gizlet_packages::storage_v2::TF1_RW_ROOT),
    };
    let private_only = MountedVolumes::from_volumes(vec![rw_dup.clone()]);
    assert!(!private_only.is_volume_mounted(&rw_dup.key));
    assert!(private_only.find_volume(&rw_dup.key).is_none());
    let previous_rom = tf1_dir.join("Roms/tf1.nes");
    assert_eq!(
        private_only.resolve_bound_path(
            Some(&rw_dup.key),
            tf1_dir.to_str(),
            previous_rom.to_str().unwrap(),
        ),
        None,
        "cached TF1 bindings must be unavailable without the public mount"
    );

    let tf1_pub = VolumeInfo {
        key: "uuid:TF1-DATA-4444".into(),
        label: P4_LABEL_V2.into(),
        mount_root: tf1_dir.clone(),
    };
    let tf2_pub = VolumeInfo {
        key: "uuid:TF2-CARD-5555".into(),
        label: "GAMES_TF2".into(),
        mount_root: tf2_dir.clone(),
    };
    let rootfs_vol = VolumeInfo {
        key: "uuid:ROOTFS-0000".into(),
        label: "ROOT".into(),
        mount_root: PathBuf::from("/"),
    };
    let dup_mounted = MountedVolumes::from_volumes(vec![
        rw_dup.clone(),
        rootfs_vol.clone(),
        tf1_pub.clone(),
        tf2_pub.clone(),
    ]);
    assert_eq!(
        dup_mounted.find_volume("uuid:TF1-DATA-4444").map(|v| v.mount_root.as_path()),
        Some(tf1_dir.as_path())
    );
    assert_eq!(
        MountedVolumes::unindexed_promptable_volume_in(
            vec![rootfs_vol, rw_dup.clone(), tf1_pub.clone(), tf2_pub.clone()],
            &AssetIndex::default(),
            &BTreeSet::new(),
        )
        .as_ref()
        .map(|v| v.key.as_str()),
        Some("uuid:TF2-CARD-5555"),
        "forbidden roots and TF1 must never be prompted as new external cards"
    );

    // End-to-end scan over TF1 + TF2 succeeds cleanly without `refusing to scan protected directory`.
    let lib = Library::new(prefix.clone());
    let summary = local_assets::scan_roots(
        &lib,
        &local_assets::AssetRulesFile::default(),
        &[tf1_dir.clone(), tf2_dir.clone()],
        &dup_mounted,
    )
    .expect("scanning TF1 + TF2 must succeed when MountedVolumes also contains a private mount");
    assert_eq!(summary.volumes_updated, 2);
    assert_eq!(summary.files_visited, 2);

    // Rematch filtering skips forbidden mount roots even when their UUID has a cached file index.
    let rematch_roots = MountedVolumes::filter_rematchable_roots(&prefix, vec![rw_dup, tf1_pub, tf2_pub]);
    assert_eq!(rematch_roots, vec![tf1_dir, tf2_dir]);

    let _ = fs::remove_dir_all(&root);
}

// ── 7. Stage 2 Request Gates & Stage 5/6 Idempotent Migration ───────────────

#[test]
fn stage2_request_migrate_v2_enforces_gates_cleans_cache_and_writes_req() {
    let root = temp_dir("stage2-req");
    let prefix = root.join("var_lib_gizlet");
    let bootfs = root.join("bootfs");
    fs::create_dir_all(&bootfs).unwrap();

    // Create rebuildable cache files that must be cleaned before measuring ext4 usage.
    let dl_cache = prefix.join("device/store/downloads/tmp.gzl");
    let rom_cache = prefix.join("device/rom-cache/dev.example.a/rom.bin");
    let app_cache = prefix.join("device/cache/apps/dev.example.a/shader.bin");
    for p in [&dl_cache, &rom_cache, &app_cache] {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, vec![7u8; 8192]).unwrap();
    }

    let lib = Library::with_tf1(prefix.clone(), None);

    // Gate 1: requires --yes
    let err = request_migrate_v2(
        &lib,
        MigrateRequestOpts {
            yes: false,
            no_reboot: true,
            bootfs_dir_override: Some(bootfs.clone()),
            disk_bytes_override: Some(32u64 << 30),
            ext4_used_mib_override: Some(1500),
            resize2fs_min_mib_override: Some(1500),
            battery_override: Some(Some(BatteryLevel { percent: 80, charging: false })),
            force_v2_base: Some(true),
            migrate_data_bytes_override: None,
        },
    )
    .unwrap_err();
    assert!(err.contains("--yes"), "{err}");

    // Gate 2: refuses battery < 50% while discharging
    let err = request_migrate_v2(
        &lib,
        MigrateRequestOpts {
            yes: true,
            no_reboot: true,
            bootfs_dir_override: Some(bootfs.clone()),
            disk_bytes_override: Some(32u64 << 30),
            ext4_used_mib_override: Some(1500),
            resize2fs_min_mib_override: Some(1500),
            battery_override: Some(Some(BatteryLevel { percent: 42, charging: false })),
            force_v2_base: Some(true),
            migrate_data_bytes_override: None,
        },
    )
    .unwrap_err();
    assert!(err.contains("42%") && err.contains("50%"), "{err}");

    // Gate 3: allows battery < 50% when connected to external power (charging)
    let res = request_migrate_v2(
        &lib,
        MigrateRequestOpts {
            yes: true,
            no_reboot: true,
            bootfs_dir_override: Some(bootfs.clone()),
            disk_bytes_override: Some(32u64 << 30),
            ext4_used_mib_override: Some(1500),
            resize2fs_min_mib_override: Some(1600),
            battery_override: Some(Some(BatteryLevel { percent: 25, charging: true })),
            force_v2_base: Some(true),
            migrate_data_bytes_override: None,
        },
    )
    .unwrap();
    assert_eq!(res.plan.final_p3_mib, 4096);
    assert!(res.freed_cache_bytes >= 3 * 8192);
    assert!(!res.reboot_triggered);
    assert!(!dl_cache.exists() && !rom_cache.exists() && !app_cache.exists());

    let req_text = fs::read_to_string(bootfs.join(MIGRATE_REQ_FILE)).unwrap();
    assert_eq!(req_text, format_migrate_req(4096));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn stage5_finish_migrate_v2_migrates_apps_shared_user_assets_and_is_idempotent() {
    let root = temp_dir("stage5-mig");
    let prefix = root.join("var_lib_gizlet");
    let tf1_root = root.join("media_tf1");
    let bootfs = root.join("bootfs");
    let stage5_marker = root.join("gizlet-migrate-v2.stage5");
    fs::create_dir_all(tf1_root.join("apps")).unwrap();
    fs::create_dir_all(tf1_root.join("shared")).unwrap();
    fs::create_dir_all(&bootfs).unwrap();
    fs::write(bootfs.join(MIGRATE_REQ_FILE), format_migrate_req(4096)).unwrap();
    fs::write(&stage5_marker, "1\n").unwrap();

    // 1. Seed legacy 3-part ext4 apps (one native with hosted .gzla, one runner app),
    //    shared data, user-assets + asset-bindings.json, AND a profile save!
    let legacy_lib = Library::with_tf1(prefix.clone(), None);
    let src = root.join("src");
    fs::create_dir_all(&src).unwrap();

    // Native app with hosted asset
    let (gzla_path, gzla_bytes) = write_gzla(
        &src,
        "dev.example.nat-assets-dlc.gzla",
        "dev.example.nat",
        "dlc",
        "assets",
        &[("levels/l1.bin", b"dlc-level-1", 0o100644)],
    );
    let gzla_sha = sha256_hex(&gzla_bytes);
    let nat_mf = json!({
        "schema": 4,
        "kind": "app",
        "id": "dev.example.nat",
        "name": "Native Legacy",
        "version": "1.0.0",
        "runtime": 1,
        "target": apps::device_target(),
        "tier": "lite",
        "entry": "bin/game",
        "icon": "icon.png",
        "assets": [{
            "name": "dlc",
            "mount": "assets",
            "size": gzla_bytes.len() as u64,
            "sha256": gzla_sha
        }]
    })
    .to_string();
    let nat_gzl = src.join("nat.gzl");
    fs::write(
        &nat_gzl,
        build_package_bytes(&[
            ("manifest.json", nat_mf.as_bytes(), 0o100644),
            ("bin/game", b"#!/bin/sh\necho legacy-native\n", 0o100755),
            ("icon.png", b"icon-nat", 0o100644),
        ]),
    )
    .unwrap();
    legacy_lib
        .install_with_assets(
            &nat_gzl,
            &[AssetInput {
                name: "dlc".into(),
                mount: "assets".into(),
                size: gzla_bytes.len() as u64,
                sha256: gzla_sha,
                source: AssetSource::File(gzla_path),
            }],
        )
        .unwrap();
    // Ensure executable bit is set on legacy ext4 binary
    fs::set_permissions(
        legacy_lib.legacy_apps_dir().join("dev.example.nat/bin/game"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();

    // Runner app (Schema 3) on legacy ext4
    let run_mf = json!({
        "schema": 3,
        "kind": "app",
        "id": "dev.example.runnerapp",
        "name": "Runner App",
        "version": "2.0.0",
        "target": apps::device_target(),
        "tier": "lite",
        "runner": "dev.example.fake-runner",
        "payload": "payload.squashfs",
        "entry": "game.sh"
    })
    .to_string();
    let run_gzl = src.join("run.gzl");
    fs::write(
        &run_gzl,
        build_package_bytes(&[
            ("manifest.json", run_mf.as_bytes(), 0o100644),
            ("payload.squashfs", b"runner-payload-blob", 0o100644),
        ]),
    )
    .unwrap();
    legacy_lib.install(&run_gzl).unwrap();

    // Legacy shared data
    let old_shared = prefix.join("device/shared/dev.example.nat");
    fs::create_dir_all(&old_shared).unwrap();
    fs::write(old_shared.join("pack.dat"), b"shared-payload-123").unwrap();

    // Legacy user-assets + asset-bindings.json
    let old_ua = prefix.join("device/user-assets/dev.example.nat/rom");
    fs::create_dir_all(&old_ua).unwrap();
    fs::write(old_ua.join("game.wad"), b"wad-contents").unwrap();
    let mut bindings = local_assets::AssetBindings::default();
    let mut slots = BTreeMap::new();
    slots.insert(
        "rom".to_string(),
        SlotBinding {
            mode: BindingMode::Unpacked,
            kind: AssetKind::Dir,
            volume: None,
            volume_root: None,
            path: old_ua.to_string_lossy().into_owned(),
            zip_entry: None,
            zip_entry_b64: None,
        },
    );
    bindings.apps.insert("dev.example.nat".into(), slots);
    local_assets::update_bindings(&prefix, |b| {
        *b = bindings.clone();
        Ok((true, ()))
    })
    .unwrap();

    // Profile save (MUST stay untouched on ext4 p3!)
    let save_file = legacy_lib.saves("dev.example.nat").join("progress.sav");
    fs::create_dir_all(save_file.parent().unwrap()).unwrap();
    fs::write(&save_file, b"precious-save-data").unwrap();

    // Simulate a leftover interrupted `.staging-dev.example.nat` from an earlier crash!
    fs::create_dir_all(tf1_root.join("apps/.staging-dev.example.nat")).unwrap();
    fs::write(tf1_root.join("apps/.staging-dev.example.nat/partial"), b"junk").unwrap();

    // 2. Run Stage 5 & 6 migration with active TF1 volume!
    let tf1 = Tf1Volume::new(tf1_root.clone(), tf1_root.clone(), "uuid:TF1-MIG", P4_LABEL_V2);
    let v2_lib = Library::with_tf1(prefix.clone(), Some(tf1.clone()));
    let summary = finish_migrate_v2(
        &v2_lib,
        FinishMigrateOpts {
            bootfs_dir_override: Some(bootfs.clone()),
            stage5_marker_override: Some(stage5_marker.clone()),
        },
    )
    .unwrap();

    assert_eq!(summary.migrated_apps, 2);
    assert_eq!(summary.skipped_already_migrated_apps, 0);
    assert_eq!(summary.migrated_shared, 1);
    assert_eq!(summary.migrated_user_assets, 1);

    // Verify native app packed to payload.sqfs + hosted .gzla preserved + old ext4 removed!
    let nat_dst = tf1.apps_public_dir().join("dev.example.nat");
    assert!(nat_dst.join(NATIVE_PAYLOAD_SQFS).is_file());
    assert!(nat_dst.join("manifest.json").is_file());
    assert_eq!(fs::read(nat_dst.join("assets/levels/l1.bin")).unwrap(), b"dlc-level-1");
    assert!(!legacy_lib.legacy_apps_dir().join("dev.example.nat").exists());

    // Verify runner app copied verbatim without repacking to payload.sqfs!
    let run_dst = tf1.apps_public_dir().join("dev.example.runnerapp");
    assert!(run_dst.join("payload.squashfs").is_file());
    assert!(!run_dst.join(NATIVE_PAYLOAD_SQFS).exists());
    assert!(!legacy_lib.legacy_apps_dir().join("dev.example.runnerapp").exists());

    // Verify shared/ migrated & old removed!
    assert_eq!(
        fs::read(tf1.shared_public_dir().join("dev.example.nat/pack.dat")).unwrap(),
        b"shared-payload-123"
    );
    assert!(!old_shared.exists());

    // Verify user-assets migrated into `apps/<id>/.gizlet/user-assets/<slot>` + bindings updated!
    let new_ua = nat_dst.join(".gizlet/user-assets/rom");
    assert_eq!(fs::read(new_ua.join("game.wad")).unwrap(), b"wad-contents");
    assert!(!old_ua.exists());
    let updated_bindings = local_assets::load_bindings(&prefix);
    assert_eq!(
        updated_bindings.apps["dev.example.nat"]["rom"].path,
        new_ua.to_string_lossy().as_ref()
    );

    // Verify profile save is 100% intact on p3!
    assert_eq!(fs::read(&save_file).unwrap(), b"precious-save-data");

    // Verify bootfs req removed, log written, stage5 marker removed, index built, done summary once!
    assert!(!bootfs.join(MIGRATE_REQ_FILE).exists());
    assert!(fs::read_to_string(bootfs.join(MIGRATE_LOG_FILE))
        .unwrap()
        .contains("stage5-6 status=ok apps=2"));
    assert!(!stage5_marker.exists());
    assert!(v2_lib.library_index_path().is_file());
    assert_eq!(v2_lib.scan().len(), 2);
    let done = take_migrate_done_summary(&prefix).expect("completion summary recorded");
    assert_eq!(done.migrated_apps, 2);
    assert!(take_migrate_done_summary(&prefix).is_none(), "summary is consumed once");

    // 3. Re-run Stage 5 after simulating an interrupted crash where an app copy remained on p3
    //    even after it was already committed on TF1 -> MUST be 100% idempotent!
    fs::create_dir_all(legacy_lib.legacy_apps_dir().join("dev.example.nat")).unwrap();
    fs::write(
        legacy_lib.legacy_apps_dir().join("dev.example.nat/manifest.json"),
        &nat_mf,
    )
    .unwrap();
    let rerun = finish_migrate_v2(
        &v2_lib,
        FinishMigrateOpts {
            bootfs_dir_override: Some(bootfs.clone()),
            stage5_marker_override: Some(stage5_marker.clone()),
        },
    )
    .unwrap();
    assert_eq!(rerun.migrated_apps, 0);
    assert_eq!(rerun.skipped_already_migrated_apps, 1);
    assert!(!legacy_lib.legacy_apps_dir().join("dev.example.nat").exists());
    assert!(nat_dst.join(NATIVE_PAYLOAD_SQFS).is_file());
    assert_eq!(v2_lib.scan().len(), 2);

    let _ = fs::remove_dir_all(&root);
}

// ── 8. Codex Review Regression Tests ────────────────────────────────────────

#[test]
fn recover_preserves_hyphenated_package_ids_and_tilde_numbered_backups() {
    let root = temp_dir("recover-hyphen");
    let prefix = root.join("prefix");
    let tf1_root = root.join("tf1");
    let tf1 = Tf1Volume::new(tf1_root.clone(), tf1_root.clone(), "uuid:TF1-HYP", P4_LABEL_V2);
    let lib = Library::with_tf1(prefix.clone(), Some(tf1.clone()));

    // 1. Hyphenated app ID in `.old-io.example.my-cool-game` MUST restore intact (not truncated).
    let app_id = "io.example.my-cool-game";
    let app_mf = serde_json::json!({
        "schema": 3, "kind": "app", "id": app_id, "name": "Cool Game",
        "version": "1.0.0", "target": apps::device_target(), "tier": "lite",
        "runner": "dev.example.runner", "payload": "game.bin", "entry": "run.sh"
    })
    .to_string();
    let old_app = tf1.apps_rw_dir().join(format!(".old-{app_id}"));
    fs::create_dir_all(&old_app).unwrap();
    fs::write(old_app.join("manifest.json"), &app_mf).unwrap();
    fs::write(old_app.join("game.bin"), b"payload").unwrap();

    // 2. Numbered duplicate backup `.old-<id>~1` cleans up once canonical `<id>` exists.
    let dup_backup = tf1.apps_rw_dir().join(format!(".old-{app_id}~1"));
    fs::create_dir_all(&dup_backup).unwrap();
    fs::write(dup_backup.join("manifest.json"), &app_mf).unwrap();

    // 3. Second hyphenated app that ONLY has a numbered backup `.old-<id2>~1` recovers to `<id2>`.
    let app_id2 = "io.example.other-game";
    let app_mf2 = serde_json::json!({
        "schema": 3, "kind": "app", "id": app_id2, "name": "Other Game",
        "version": "1.0.0", "target": apps::device_target(), "tier": "lite",
        "runner": "dev.example.runner", "payload": "game.bin", "entry": "run.sh"
    })
    .to_string();
    let old_app2 = tf1.apps_rw_dir().join(format!(".old-{app_id2}~1"));
    fs::create_dir_all(&old_app2).unwrap();
    fs::write(old_app2.join("manifest.json"), &app_mf2).unwrap();
    fs::write(old_app2.join("game.bin"), b"payload2").unwrap();

    let found = lib.scan();
    let ids: BTreeSet<String> = found.into_iter().map(|a| a.manifest.id).collect();
    assert!(ids.contains(app_id), "hyphenated ID must recover intact: {ids:?}");
    assert!(ids.contains(app_id2), "tilde-numbered backup must recover intact: {ids:?}");
    assert!(!tf1.apps_rw_dir().join("io.example.my").exists(), "must not truncate at hyphen");
    assert!(!old_app.exists());
    assert!(!dup_backup.exists());
    assert!(!old_app2.exists());

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn canonicalizing_renamed_tf1_app_updates_unpacked_asset_bindings() {
    let root = temp_dir("canon-bindings");
    let prefix = root.join("prefix");
    let tf1_root = root.join("tf1");
    let tf1 = Tf1Volume::new(tf1_root.clone(), tf1_root.clone(), "uuid:TF1-CANON", P4_LABEL_V2);
    let lib = Library::with_tf1(prefix.clone(), Some(tf1.clone()));

    let app_id = "dev.example.my-port";
    let renamed_dir = tf1.apps_rw_dir().join("My Renamed Port");
    let old_ua_slot = renamed_dir.join(".gizlet/user-assets/gamedata");
    fs::create_dir_all(&old_ua_slot).unwrap();
    let mf_v1 = serde_json::json!({
        "schema": 5, "kind": "app", "id": app_id, "name": "My Port",
        "version": "1.0.0", "target": apps::device_target(), "tier": "lite",
        "runner": "dev.example.runner", "payload": "port.sqfs", "entry": "run.sh",
        "assets": [{ "name": "gamedata", "kind": "dir", "download": false, "mount": "data", "required": true }]
    })
    .to_string();
    fs::write(renamed_dir.join("manifest.json"), &mf_v1).unwrap();
    fs::write(renamed_dir.join("port.sqfs"), b"v1").unwrap();
    fs::write(old_ua_slot.join("level1.pak"), b"imported-data").unwrap();

    // Seed an Unpacked binding pointing inside the user-renamed folder.
    let old_pub_path = tf1
        .apps_public_dir()
        .join("My Renamed Port/.gizlet/user-assets/gamedata")
        .to_string_lossy()
        .into_owned();
    local_assets::update_bindings(&prefix, |b| {
        b.apps.entry(app_id.into()).or_default().insert(
            "gamedata".into(),
            SlotBinding {
                mode: BindingMode::Unpacked,
                kind: AssetKind::Dir,
                volume: None,
                volume_root: None,
                path: old_pub_path.clone(),
                zip_entry: None,
                zip_entry_b64: None,
            },
        );
        Ok((true, ()))
    })
    .unwrap();

    // Install v2 via Store update: canonicalizes into `apps/<id>/` and rewrites binding!
    let mf_v2 = serde_json::json!({
        "schema": 5, "kind": "app", "id": app_id, "name": "My Port",
        "version": "2.0.0", "target": apps::device_target(), "tier": "lite",
        "runner": "dev.example.runner", "payload": "port.sqfs", "entry": "run.sh",
        "assets": [{ "name": "gamedata", "kind": "dir", "download": false, "mount": "data", "required": true }]
    })
    .to_string();
    let pkg = root.join("port-v2.gizlet");
    fs::write(
        &pkg,
        build_package_bytes(&[
            ("manifest.json", mf_v2.as_bytes(), 0o100644),
            ("port.sqfs", b"v2-payload", 0o100644),
        ]),
    )
    .unwrap();

    let installed = lib.install(&pkg).unwrap();
    assert_eq!(installed.manifest.version, "2.0.0");
    assert!(!renamed_dir.exists(), "renamed folder should be replaced by canonical dir");
    let expected_new_slot = tf1.apps_public_dir().join(app_id).join(".gizlet/user-assets/gamedata");
    assert_eq!(fs::read(expected_new_slot.join("level1.pak")).unwrap(), b"imported-data");

    let bindings = local_assets::load_bindings(&prefix);
    assert_eq!(
        bindings.apps[app_id]["gamedata"].path,
        expected_new_slot.to_string_lossy().as_ref(),
        "unpacked binding must be updated to canonical apps/<id>/.gizlet/user-assets path"
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn stage5_shared_migration_materializes_in_tree_symlinks_and_rejects_dangling_or_escaping() {
    use std::os::unix::fs::symlink;

    // 1. Valid in-tree file and directory symlinks (`current -> versions/v1`) are materialized cleanly.
    let root = temp_dir("mig-symlink-ok");
    let prefix = root.join("prefix");
    let tf1_root = root.join("tf1");
    let bootfs = root.join("bootfs");
    fs::create_dir_all(&bootfs).unwrap();
    fs::create_dir_all(&tf1_root).unwrap();
    fs::write(bootfs.join(MIGRATE_REQ_FILE), format_migrate_req(4096)).unwrap();

    let shared_src = prefix.join("device/shared/dev.example.books");
    fs::create_dir_all(shared_src.join("versions/v1")).unwrap();
    fs::write(shared_src.join("versions/v1/chapter1.txt"), b"hello-symlink").unwrap();
    symlink("versions/v1", shared_src.join("current")).unwrap();
    symlink("versions/v1/chapter1.txt", shared_src.join("latest.txt")).unwrap();

    let tf1 = Tf1Volume::new(tf1_root.clone(), tf1_root.clone(), "uuid:TF1-SYM", P4_LABEL_V2);
    let lib = Library::with_tf1(prefix.clone(), Some(tf1.clone()));
    let summary = finish_migrate_v2(
        &lib,
        FinishMigrateOpts {
            bootfs_dir_override: Some(bootfs.clone()),
            stage5_marker_override: Some(root.join("stage5")),
        },
    )
    .unwrap();
    assert_eq!(summary.migrated_shared, 1);
    assert_eq!(
        fs::read(tf1.shared_public_dir().join("dev.example.books/current/chapter1.txt")).unwrap(),
        b"hello-symlink"
    );
    assert_eq!(
        fs::read(tf1.shared_public_dir().join("dev.example.books/latest.txt")).unwrap(),
        b"hello-symlink"
    );
    assert!(!shared_src.exists());
    let _ = fs::remove_dir_all(&root);

    // 2. Dangling symlink aborts migration and preserves source directory & .req intact.
    let root_bad = temp_dir("mig-symlink-bad");
    let prefix_bad = root_bad.join("prefix");
    let tf1_bad = root_bad.join("tf1");
    let bootfs_bad = root_bad.join("bootfs");
    fs::create_dir_all(&bootfs_bad).unwrap();
    fs::create_dir_all(&tf1_bad).unwrap();
    fs::write(bootfs_bad.join(MIGRATE_REQ_FILE), format_migrate_req(4096)).unwrap();

    let bad_shared = prefix_bad.join("device/shared/dev.example.broken");
    fs::create_dir_all(&bad_shared).unwrap();
    fs::write(bad_shared.join("keep.dat"), b"do-not-lose").unwrap();
    symlink("missing-target", bad_shared.join("dangling")).unwrap();

    let tf1_b = Tf1Volume::new(tf1_bad.clone(), tf1_bad.clone(), "uuid:TF1-BAD", P4_LABEL_V2);
    let lib_b = Library::with_tf1(prefix_bad.clone(), Some(tf1_b));
    let err = finish_migrate_v2(
        &lib_b,
        FinishMigrateOpts {
            bootfs_dir_override: Some(bootfs_bad.clone()),
            stage5_marker_override: Some(root_bad.join("stage5")),
        },
    )
    .unwrap_err();
    assert!(err.contains("dangling symlink"), "unexpected error: {err}");
    assert!(bad_shared.join("keep.dat").is_file(), "source shared dir must be preserved on error");
    assert!(bootfs_bad.join(MIGRATE_REQ_FILE).is_file(), ".req must remain on error");
    let _ = fs::remove_dir_all(&root_bad);
}

#[test]
fn stage5_user_assets_retains_source_and_req_when_binding_persistence_fails() {
    let root = temp_dir("mig-bind-fail");
    let prefix = root.join("prefix");
    let tf1_root = root.join("tf1");
    let bootfs = root.join("bootfs");
    fs::create_dir_all(&bootfs).unwrap();
    fs::create_dir_all(&tf1_root).unwrap();
    fs::write(bootfs.join(MIGRATE_REQ_FILE), format_migrate_req(4096)).unwrap();

    let app_id = "dev.example.ua";
    // App already exists on TF1.
    fs::create_dir_all(tf1_root.join("apps").join(app_id)).unwrap();
    // Legacy user-assets exist on p3.
    let old_ua = prefix.join("device/user-assets").join(app_id).join("rom");
    fs::create_dir_all(&old_ua).unwrap();
    fs::write(old_ua.join("game.bin"), b"important-rom").unwrap();

    // Force `update_bindings` to fail by making `asset-bindings.lock` a directory!
    let lock_as_dir = prefix.join("device/store/asset-bindings.lock");
    fs::create_dir_all(&lock_as_dir).unwrap();

    let tf1 = Tf1Volume::new(tf1_root.clone(), tf1_root.clone(), "uuid:TF1-BF", P4_LABEL_V2);
    let lib = Library::with_tf1(prefix.clone(), Some(tf1));
    let err = finish_migrate_v2(
        &lib,
        FinishMigrateOpts {
            bootfs_dir_override: Some(bootfs.clone()),
            stage5_marker_override: Some(root.join("stage5")),
        },
    )
    .unwrap_err();
    assert!(err.contains("cannot persist updated asset bindings"), "unexpected error: {err}");
    assert!(old_ua.join("game.bin").is_file(), "old user-assets must NOT be deleted when binding save fails");
    assert!(bootfs.join(MIGRATE_REQ_FILE).is_file(), ".req must stay for retry");

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn native_app_with_declared_rootfs_keeps_rootfs_accessible_outside_payload_sqfs() {
    let root = temp_dir("native-rootfs");
    let (lib, tf1) = make_tf1_library(&root);
    let src = root.join("src");
    fs::create_dir_all(&src).unwrap();

    let id = "dev.example.native-rootfs";
    let mf = json!({
        "schema": 1,
        "id": id,
        "name": "Native Rootfs App",
        "version": "1.0.0",
        "runtime": 1,
        "target": apps::device_target(),
        "tier": "lite",
        "entry": "bin/game",
        "rootfs": "runtime/root.sqfs"
    })
    .to_string();
    let pkg = src.join("rootfs-app.gzl");
    fs::write(
        &pkg,
        build_package_bytes(&[
            ("manifest.json", mf.as_bytes(), 0o100644),
            ("bin/game", b"#!/bin/sh\necho hi\n", 0o100755),
            ("runtime/root.sqfs", b"hsqs-fake-rootfs-image", 0o100644),
        ]),
    )
    .unwrap();

    let installed = lib.install(&pkg).unwrap();
    let app_dir = tf1.apps_public_dir().join(id);
    assert!(app_dir.join(NATIVE_PAYLOAD_SQFS).is_file(), "native payload.sqfs must exist");
    assert_eq!(
        fs::read(app_dir.join("runtime/root.sqfs")).unwrap(),
        b"hsqs-fake-rootfs-image",
        "declared rootfs must stay directly accessible on TF1 outside payload.sqfs"
    );
    assert_eq!(
        installed.manifest.rootfs_problem(Some(&app_dir)),
        None,
        "rootfs_problem must succeed before payload.sqfs mount"
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn exfat_migration_detects_case_insensitive_filename_collisions() {
    use gizlet_packages::storage_v2::find_case_collision;

    // 1. Always-run deterministic detector tests (even on case-insensitive macOS APFS).
    assert_eq!(find_case_collision(["a.txt", "b.txt", "sub"]), None);
    let hit = find_case_collision(["Foo.dat", "other.txt", "foo.dat"]);
    assert_eq!(hit, Some(("Foo.dat".into(), "foo.dat".into())));

    // 2. End-to-end Stage 5 shared-dir test on case-sensitive filesystems (Linux CI ext4).
    let root = temp_dir("case-collision");
    let probe_a = root.join("ProbeCase");
    let probe_b = root.join("probecase");
    fs::write(&probe_a, b"A").unwrap();
    fs::write(&probe_b, b"B").unwrap();
    let case_sensitive = fs::read(&probe_a).unwrap() == b"A" && fs::read(&probe_b).unwrap() == b"B";
    if case_sensitive {
        let prefix = root.join("prefix");
        let tf1_root = root.join("tf1");
        let bootfs = root.join("bootfs");
        fs::create_dir_all(&bootfs).unwrap();
        fs::create_dir_all(&tf1_root).unwrap();
        fs::write(bootfs.join(MIGRATE_REQ_FILE), format_migrate_req(4096)).unwrap();

        let shared_src = prefix.join("device/shared/dev.example.caseclash");
        fs::create_dir_all(&shared_src).unwrap();
        fs::write(shared_src.join("Foo.dat"), b"UPPER").unwrap();
        fs::write(shared_src.join("foo.dat"), b"lower").unwrap();

        let tf1 = Tf1Volume::new(tf1_root.clone(), tf1_root.clone(), "uuid:TF1-CASE", P4_LABEL_V2);
        let lib = Library::with_tf1(prefix.clone(), Some(tf1));
        let err = finish_migrate_v2(
            &lib,
            FinishMigrateOpts {
                bootfs_dir_override: Some(bootfs.clone()),
                stage5_marker_override: Some(root.join("stage5")),
            },
        )
        .unwrap_err();
        assert!(err.contains("case-insensitive filename collision"), "unexpected error: {err}");
        assert_eq!(fs::read(shared_src.join("Foo.dat")).unwrap(), b"UPPER");
        assert_eq!(fs::read(shared_src.join("foo.dat")).unwrap(), b"lower");
        assert!(bootfs.join(MIGRATE_REQ_FILE).is_file(), ".req must remain on collision");
    }

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn origin_reconciliation_skips_while_store_lock_is_held_and_prunes_once_free() {
    let root = temp_dir("origin-lock");
    let (lib, tf1) = make_tf1_library(&root);
    let src = root.join("src");
    fs::create_dir_all(&src).unwrap();

    let gzl = write_native_gzl(&src, "demo.gzl", "dev.example.locked", "Locked App", "1.0.0", &[]);
    lib.install(&gzl).unwrap();

    // Seed origins.json and scan once so prev_ids knows `dev.example.locked`.
    let store_dir = lib.device_dir().join("store");
    fs::create_dir_all(&store_dir).unwrap();
    let origins_path = store_dir.join("origins.json");
    fs::write(
        &origins_path,
        serde_json::json!({
            "dev.example.locked": {
                "repo": "gizlet/demo",
                "version": "1.0.0",
                "tag": "v1.0.0",
                "sha256": "a".repeat(64),
                "channel": "stable"
            }
        })
        .to_string(),
    )
    .unwrap();
    assert_eq!(lib.scan().len(), 1);

    // Delete app externally while a concurrent Store operation holds `device/store/.lock`.
    fs::remove_dir_all(tf1.apps_rw_dir().join("dev.example.locked")).unwrap();
    let lock_file = gizlet_base::FileLock::lock(&store_dir.join(".lock")).unwrap();

    // Scan while Store lock is held must NOT overwrite/prune origins.json!
    assert_eq!(lib.scan().len(), 0);
    let still_present = fs::read_to_string(&origins_path).unwrap();
    assert!(
        still_present.contains("dev.example.locked"),
        "origins.json must not be modified while Store lock is held: {still_present}"
    );

    // Release Store lock: the very next `lib.scan()` retries and prunes the stale origin!
    drop(lock_file);
    assert_eq!(lib.scan().len(), 0);
    let after = fs::read_to_string(&origins_path).unwrap();
    assert!(!after.contains("dev.example.locked"), "stale origin should be pruned on next scan once unlocked: {after}");

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn stage2_rejects_migration_when_p4_cannot_hold_migrated_apps_and_shared_data() {
    let root = temp_dir("p4-capacity");
    let prefix = root.join("prefix");
    let bootfs = root.join("bootfs");
    fs::create_dir_all(&prefix).unwrap();
    fs::create_dir_all(&bootfs).unwrap();
    let lib = Library::new(prefix);

    // 8 GiB card with 5 GiB used -> p3 needs 6144 MiB, leaving ~1712 MiB p4,
    // which CANNOT hold 3 GiB of shared downloads + apps!
    let err = request_migrate_v2(
        &lib,
        MigrateRequestOpts {
            yes: true,
            no_reboot: true,
            bootfs_dir_override: Some(bootfs.clone()),
            disk_bytes_override: Some(8u64 << 30),
            ext4_used_mib_override: Some(5120),
            resize2fs_min_mib_override: Some(5120),
            battery_override: Some(Some(BatteryLevel { percent: 90, charging: true })),
            force_v2_base: Some(true),
            migrate_data_bytes_override: Some(3u64 << 30),
        },
    )
    .unwrap_err();
    assert!(err.contains("requires at least"), "unexpected error: {err}");
    assert!(!bootfs.join(MIGRATE_REQ_FILE).exists(), "must not write .req when p4 is too small");

    // 64 GiB card with the same 5 GiB used & 3 GiB migrated data succeeds cleanly!
    let ok = request_migrate_v2(
        &lib,
        MigrateRequestOpts {
            yes: true,
            no_reboot: true,
            bootfs_dir_override: Some(bootfs.clone()),
            disk_bytes_override: Some(64u64 << 30),
            ext4_used_mib_override: Some(5120),
            resize2fs_min_mib_override: Some(5120),
            battery_override: Some(Some(BatteryLevel { percent: 90, charging: true })),
            force_v2_base: Some(true),
            migrate_data_bytes_override: Some(3u64 << 30),
        },
    )
    .unwrap();
    assert!(ok.plan.p4_mib > 50_000);
    assert!(bootfs.join(MIGRATE_REQ_FILE).is_file());

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn stage5_retry_replaces_same_length_corrupt_destination_file_instead_of_losing_data() {
    let root = temp_dir("corrupt-retry");
    let prefix = root.join("prefix");
    let tf1_root = root.join("tf1");
    let bootfs = root.join("bootfs");
    fs::create_dir_all(&bootfs).unwrap();
    fs::create_dir_all(&tf1_root).unwrap();
    fs::write(bootfs.join(MIGRATE_REQ_FILE), format_migrate_req(4096)).unwrap();

    // Intact 16-byte file still on p3.
    let old_shared = prefix.join("device/shared/dev.example.books");
    fs::create_dir_all(&old_shared).unwrap();
    fs::write(old_shared.join("audio.mp3"), b"REAL-AUDIO-BYTES").unwrap();

    // Simulate power loss leaving a same-length (16-byte) all-zero corrupt file on TF1!
    let dst_shared = tf1_root.join("shared/dev.example.books");
    fs::create_dir_all(&dst_shared).unwrap();
    fs::write(dst_shared.join("audio.mp3"), &[0u8; 16]).unwrap();

    let tf1 = Tf1Volume::new(tf1_root.clone(), tf1_root.clone(), "uuid:TF1-CORRUPT", P4_LABEL_V2);
    let lib = Library::with_tf1(prefix.clone(), Some(tf1));
    let summary = finish_migrate_v2(
        &lib,
        FinishMigrateOpts {
            bootfs_dir_override: Some(bootfs.clone()),
            stage5_marker_override: Some(root.join("stage5")),
        },
    )
    .unwrap();
    assert_eq!(summary.migrated_shared, 1);
    assert_eq!(
        fs::read(dst_shared.join("audio.mp3")).unwrap(),
        b"REAL-AUDIO-BYTES",
        "retry must compare contents and overwrite same-length corrupt file from intact p3 source"
    );
    assert!(!old_shared.exists());

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn install_service_rejects_id_conflict_with_renamed_app_or_pending_gzl() {
    let root = temp_dir("svc-app-conflict");
    let (lib, tf1) = make_tf1_library(&root);
    let src = root.join("src");
    fs::create_dir_all(&src).unwrap();

    // 1. User-renamed app directory holding `dev.example.clash`.
    let app_gzl = write_native_gzl(&src, "clash.gzl", "dev.example.clash", "Clash App", "1.0.0", &[]);
    lib.install(&app_gzl).unwrap();
    fs::rename(
        tf1.apps_rw_dir().join("dev.example.clash"),
        tf1.apps_rw_dir().join("My Renamed Clash"),
    )
    .unwrap();

    let svc_mf = json!({
        "schema": 2,
        "kind": "service",
        "id": "dev.example.clash",
        "name": "Clash Service",
        "version": "1.0.0",
        "target": apps::device_target(),
        "tier": "lite",
        "entry": "bin/svc",
        "settings": "bin/settings"
    })
    .to_string();
    let svc_pkg = src.join("clash-svc.gzl");
    fs::write(
        &svc_pkg,
        build_package_bytes(&[
            ("manifest.json", svc_mf.as_bytes(), 0o100644),
            ("bin/svc", b"#!/bin/sh\necho svc\n", 0o100755),
            ("bin/settings", b"#!/bin/sh\necho settings\n", 0o100755),
        ]),
    )
    .unwrap();

    let err = lib.install(&svc_pkg).unwrap_err().to_string();
    assert!(
        err.contains("is installed as an app"),
        "service install must reject conflict with renamed app dir: {err}"
    );

    // 2. Pending dropped `.gzl` file holding `dev.example.clash`.
    fs::remove_dir_all(tf1.apps_rw_dir().join("My Renamed Clash")).unwrap();
    fs::copy(&app_gzl, tf1.apps_rw_dir().join("DroppedClash.gzl")).unwrap();
    let err2 = lib.install(&svc_pkg).unwrap_err().to_string();
    assert!(
        err2.contains("is installed as an app"),
        "service install must reject conflict with pending .gzl app: {err2}"
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn canonical_dir_occupied_by_other_app_validates_manifest_id_and_is_not_deleted() {
    let root = temp_dir("canon-occupied");
    let (lib, tf1) = make_tf1_library(&root);
    let src = root.join("src");
    fs::create_dir_all(&src).unwrap();

    let id_a = "dev.example.app-a";
    let id_b = "dev.example.app-b";
    let gzl_a = write_native_gzl(&src, "a.gzl", id_a, "App A", "1.0.0", &[]);
    let gzl_b = write_native_gzl(&src, "b.gzl", id_b, "App B", "1.0.0", &[]);
    lib.install(&gzl_a).unwrap();
    lib.install(&gzl_b).unwrap();

    // User renames App A -> `My Folder A`, and renames App B -> `dev.example.app-a`!
    fs::rename(tf1.apps_rw_dir().join(id_a), tf1.apps_rw_dir().join("My Folder A")).unwrap();
    fs::rename(tf1.apps_rw_dir().join(id_b), tf1.apps_rw_dir().join(id_a)).unwrap();

    // Lookup MUST check manifest.id, NOT trust the folder basename!
    let got_a = lib.get(id_a).unwrap();
    assert_eq!(got_a.manifest.id, id_a);
    assert_eq!(got_a.dir, tf1.apps_public_dir().join("My Folder A"));
    let got_b = lib.get(id_b).unwrap();
    assert_eq!(got_b.manifest.id, id_b);
    assert_eq!(got_b.dir, tf1.apps_public_dir().join(id_a));

    // Updating App A when `apps/dev.example.app-a` is occupied by App B MUST refuse cleanly
    // and leave App B completely intact!
    let gzl_a_v2 = write_native_gzl(&src, "a-v2.gzl", id_a, "App A", "2.0.0", &[]);
    let err = lib.install(&gzl_a_v2).unwrap_err();
    assert!(
        err.contains("occupied by another app") && err.contains(id_b),
        "expected occupied error naming {id_b}, got: {err}"
    );
    assert_eq!(lib.get(id_b).unwrap().manifest.id, id_b);
    assert_eq!(lib.get(id_a).unwrap().manifest.version, "1.0.0");

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn uninstall_and_install_remove_stale_pending_gzl_and_duplicate_dirs_for_id() {
    let root = temp_dir("uninstall-all");
    let (lib, tf1) = make_tf1_library(&root);
    let src = root.join("src");
    fs::create_dir_all(&src).unwrap();

    let id = "dev.example.resurrect";
    let v1_gzl = write_native_gzl(&src, "v1.gzl", id, "App", "1.0.0", &[]);
    let v2_gzl = write_native_gzl(&src, "v2.gzl", id, "App", "2.0.0", &[]);

    // 1. User drops unlaunched v1.gzl into apps/, then installs v2 via Store.
    let dropped_v1 = tf1.apps_rw_dir().join("dropped-v1.gzl");
    fs::copy(&v1_gzl, &dropped_v1).unwrap();
    let installed = lib.install(&v2_gzl).unwrap();
    assert_eq!(installed.manifest.version, "2.0.0");
    assert!(!dropped_v1.exists(), "installing v2 must clear stale pending v1.gzl");

    // 2. Also simulate a duplicate renamed dir + another dropped .gzl before uninstall.
    let save_file = lib.saves(id).join("save.dat");
    fs::create_dir_all(save_file.parent().unwrap()).unwrap();
    fs::write(&save_file, b"keep-save").unwrap();
    let dup_dir = tf1.apps_rw_dir().join("Duplicate Copy");
    fs::create_dir_all(&dup_dir).unwrap();
    fs::copy(tf1.apps_rw_dir().join(id).join("manifest.json"), dup_dir.join("manifest.json")).unwrap();
    let dropped_again = tf1.apps_rw_dir().join("again-v1.gzl");
    fs::copy(&v1_gzl, &dropped_again).unwrap();

    lib.remove(id).unwrap();
    assert!(lib.scan().is_empty(), "uninstall must remove canonical, duplicate dirs, and pending .gzl");
    assert!(!tf1.apps_rw_dir().join(id).exists());
    assert!(!dup_dir.exists());
    assert!(!dropped_again.exists());
    assert_eq!(fs::read(&save_file).unwrap(), b"keep-save", "profile saves must survive uninstall");

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn stage_native_app_for_tf1_packs_directly_with_zero_ext4_scratch_and_exclusions() {
    let root = temp_dir("zero-scratch-sqfs");
    let src_app = root.join("src-app");
    let dst_stage = root.join("tf1-stage");
    let ro_ext4_parent = root.join("never-touched-ext4");
    fs::create_dir_all(src_app.join("bin")).unwrap();
    fs::create_dir_all(src_app.join("data")).unwrap();
    fs::create_dir_all(src_app.join("assets/levels")).unwrap();
    fs::create_dir_all(src_app.join("runtime")).unwrap();
    fs::create_dir_all(src_app.join(".gizlet/assets")).unwrap();
    fs::create_dir_all(&ro_ext4_parent).unwrap();
    // Make `ro_ext4_parent` read-only so any scratch write attempt fails immediately.
    fs::set_permissions(&ro_ext4_parent, fs::Permissions::from_mode(0o555)).unwrap();

    let id = "dev.example.big-native";
    let mf_str = json!({
        "schema": 4,
        "kind": "app",
        "id": id,
        "name": "Big Native",
        "version": "1.0.0",
        "runtime": 1,
        "target": apps::device_target(),
        "tier": "lite",
        "entry": "bin/game",
        "rootfs": "runtime/root.sqfs",
        "assets": [{
            "name": "dlc",
            "mount": "assets",
            "size": 100,
            "sha256": "a".repeat(64)
        }]
    })
    .to_string();
    let manifest = apps::Manifest::parse(&mf_str).unwrap();
    fs::write(src_app.join("manifest.json"), &mf_str).unwrap();
    fs::write(src_app.join("bin/game"), b"#!/bin/sh\necho ok\n").unwrap();
    fs::set_permissions(src_app.join("bin/game"), fs::Permissions::from_mode(0o644)).unwrap();
    fs::write(src_app.join("data/level1.txt"), b"level-data").unwrap();
    fs::write(src_app.join("assets/levels/L1.bin"), b"dlc-bytes").unwrap();
    fs::write(
        src_app.join(".gizlet/assets/dlc.CHECKSUMS"),
        format!("{}  levels/L1.bin\n", "b".repeat(64)),
    )
    .unwrap();
    fs::write(src_app.join("runtime/root.sqfs"), b"fake-rootfs").unwrap();

    gizlet_packages::storage_v2::stage_native_app_for_tf1(
        &src_app,
        &manifest,
        &dst_stage,
        &ro_ext4_parent,
    )
    .unwrap();

    // Zero files written to `work_ext4_parent`, and no leftover `.sqfs-exclude-*` in staging.
    assert_eq!(fs::read_dir(&ro_ext4_parent).unwrap().count(), 0);
    assert!(
        !fs::read_dir(&dst_stage)
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with(".sqfs-exclude-")),
        "exclude file must be cleaned up"
    );
    let sqfs = dst_stage.join(NATIVE_PAYLOAD_SQFS);
    assert!(sqfs.is_file());
    assert_eq!(fs::read(dst_stage.join("runtime/root.sqfs")).unwrap(), b"fake-rootfs");
    assert_eq!(fs::read(dst_stage.join("assets/levels/L1.bin")).unwrap(), b"dlc-bytes");
    assert!(dst_stage.join(".gizlet/assets/dlc.CHECKSUMS").is_file());

    // Verify SquashFS contents if `unsquashfs` is installed.
    if let Ok(out) = std::process::Command::new("unsquashfs").args(["-ll"]).arg(&sqfs).output() {
        assert!(out.status.success(), "unsquashfs failed: {}", String::from_utf8_lossy(&out.stderr));
        let listing = String::from_utf8_lossy(&out.stdout);
        assert!(listing.contains("bin/game"), "payload must contain bin/game:\n{listing}");
        assert!(listing.contains("-rwxr-xr-x") && listing.contains("bin/game"), "bin/game must be 0755:\n{listing}");
        assert!(listing.contains("data/level1.txt"), "payload must contain data/level1.txt:\n{listing}");
        assert!(!listing.contains(".gizlet"), "payload must exclude .gizlet:\n{listing}");
        assert!(!listing.contains("L1.bin"), "payload must exclude hosted asset:\n{listing}");
        assert!(!listing.contains("runtime/root.sqfs"), "payload must exclude rootfs:\n{listing}");
    }

    fs::set_permissions(&ro_ext4_parent, fs::Permissions::from_mode(0o755)).unwrap();

    // Also verify the 3072 MiB used / 3200 MiB resize2fs -P / 2 GiB native app case passes
    // preflight cleanly without needing extra ext4 scratch headroom (p3 stays 4096 MiB).
    let prefix = root.join("prefix");
    let bootfs = root.join("bootfs");
    fs::create_dir_all(&prefix).unwrap();
    fs::create_dir_all(&bootfs).unwrap();
    let lib = Library::new(prefix);
    let plan = request_migrate_v2(
        &lib,
        MigrateRequestOpts {
            yes: true,
            no_reboot: true,
            bootfs_dir_override: Some(bootfs),
            disk_bytes_override: Some(32u64 << 30),
            ext4_used_mib_override: Some(3072),
            resize2fs_min_mib_override: Some(3200),
            battery_override: Some(Some(BatteryLevel { percent: 80, charging: true })),
            force_v2_base: Some(true),
            migrate_data_bytes_override: Some(2u64 << 30),
        },
    )
    .unwrap();
    assert_eq!(plan.plan.final_p3_mib, 4096);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn tf1_app_install_stages_on_tf1_not_p3_and_preserves_sqfs_modes() {
    let root = temp_dir("tf1-stage");
    let (lib, tf1) = make_tf1_library(&root);
    let pkg_dir = root.join("pkgs");
    fs::create_dir_all(&pkg_dir).unwrap();

    // Build a native app (with an executable with a space in its name, a non-exec data file,
    // and an entry whose ZIP mode lacks +x) and a runner app (with a payload file).
    let target = apps::device_target();
    let native_mf = json!({
        "schema": 2,
        "kind": "app",
        "id": "dev.example.native-stage",
        "name": "Native Stage",
        "version": "1.0.0",
        "entry": "bin/run",
        "target": target,
        "tier": "lite",
    })
    .to_string();
    let native_bytes = build_package_bytes(&[
        ("manifest.json", native_mf.as_bytes(), 0o100644),
        ("bin/run", b"#!/bin/sh\necho hi\n", 0o100644),
        ("bin/my tool", b"#!/bin/sh\necho tool\n", 0o100755),
        ("data/cfg.txt", b"hello=1\n", 0o100644),
    ]);
    let native_gzl = pkg_dir.join("native.gzl");
    fs::write(&native_gzl, &native_bytes).unwrap();

    let runner_mf = json!({
        "schema": 3,
        "kind": "app",
        "id": "dev.example.runner-stage",
        "name": "Runner Stage",
        "version": "1.0.0",
        "runner": "dev.gizlet.dummy-runner",
        "entry": "game.rom",
        "target": target,
        "tier": "lite",
    })
    .to_string();
    let runner_bytes = build_package_bytes(&[
        ("manifest.json", runner_mf.as_bytes(), 0o100644),
        ("game.rom", b"ROMDATA", 0o100644),
    ]);
    let runner_gzl = pkg_dir.join("runner.gzl");
    fs::write(&runner_gzl, &runner_bytes).unwrap();

    // Pre-create only the lock files inside `p3`'s `device/packages/apps/` and lock the directory
    // read-only (`0555`) so any attempt to create `.install-*` on `p3` fails with EACCES.
    let p3_apps = lib.legacy_apps_dir();
    fs::create_dir_all(&p3_apps).unwrap();
    fs::write(p3_apps.join(".lock"), b"").unwrap();
    fs::write(p3_apps.join(".running-dev.example.native-stage"), b"").unwrap();
    fs::write(p3_apps.join(".running-dev.example.runner-stage"), b"").unwrap();
    fs::set_permissions(&p3_apps, fs::Permissions::from_mode(0o555)).unwrap();

    let verified = lib.verify_package(&native_gzl, "dev.example.native-stage", Kind::App).unwrap();
    assert_eq!(verified.id, "dev.example.native-stage");

    let installed_native = lib.install(&native_gzl).unwrap();
    assert_eq!(installed_native.manifest.id, "dev.example.native-stage");
    let installed_runner = lib.install(&runner_gzl).unwrap();
    assert_eq!(installed_runner.manifest.id, "dev.example.runner-stage");
    assert_eq!(
        fs::read(tf1.apps_rw_dir().join("dev.example.runner-stage/game.rom")).unwrap(),
        b"ROMDATA"
    );

    // No stray `.install-*` or `.staging-*` left behind on TF1.
    for e in fs::read_dir(tf1.apps_rw_dir()).unwrap().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        assert!(!name.starts_with(".install-") && !name.starts_with(".staging-"), "leftover {name}");
    }

    // Restore permissions before simulating exFAT 0770 modes on every file in `src_unpacked`.
    assert_eq!(fs::metadata(&p3_apps).unwrap().permissions().mode() & 0o777, 0o555);
    fs::set_permissions(&p3_apps, fs::Permissions::from_mode(0o755)).unwrap();

    let exfat_src = root.join("exfat-src");
    fs::create_dir_all(exfat_src.join("bin")).unwrap();
    fs::create_dir_all(exfat_src.join("data")).unwrap();
    fs::write(exfat_src.join("manifest.json"), &native_mf).unwrap();
    fs::write(exfat_src.join("bin/run"), b"#!/bin/sh\necho hi\n").unwrap();
    fs::write(exfat_src.join("bin/my tool"), b"#!/bin/sh\necho tool\n").unwrap();
    fs::write(exfat_src.join("data/cfg.txt"), b"hello=1\n").unwrap();
    for p in [
        exfat_src.as_path(),
        &exfat_src.join("bin"),
        &exfat_src.join("data"),
        &exfat_src.join("manifest.json"),
        &exfat_src.join("bin/run"),
        &exfat_src.join("bin/my tool"),
        &exfat_src.join("data/cfg.txt"),
    ] {
        fs::set_permissions(p, fs::Permissions::from_mode(0o770)).unwrap();
    }
    let exfat_dst = root.join("exfat-dst");
    let execs: BTreeSet<String> = ["bin/run".into(), "bin/my tool".into()].into_iter().collect();
    gizlet_packages::storage_v2::stage_native_app_for_tf1_with_modes(
        &exfat_src,
        &verified,
        &exfat_dst,
        Some(&execs),
        true,
    )
    .unwrap();
    assert!(!exfat_src.join("manifest.json").exists(), "move_plain should rename plain metadata");
    if let Ok(out) = std::process::Command::new("unsquashfs")
        .args(["-ll"])
        .arg(exfat_dst.join(NATIVE_PAYLOAD_SQFS))
        .output()
    {
        assert!(out.status.success(), "unsquashfs failed: {}", String::from_utf8_lossy(&out.stderr));
        let listing = String::from_utf8_lossy(&out.stdout);
        let line_for = |suffix: &str| {
            listing
                .lines()
                .find(|l| l.ends_with(suffix))
                .unwrap_or_else(|| panic!("missing {suffix} in:\n{listing}"))
        };
        assert!(line_for("squashfs-root").starts_with("drwxr-xr-x"), "root mode:\n{listing}");
        assert!(line_for("squashfs-root/bin").starts_with("drwxr-xr-x"), "bin mode:\n{listing}");
        assert!(line_for("squashfs-root/bin/run").starts_with("-rwxr-xr-x"), "run mode:\n{listing}");
        assert!(line_for("squashfs-root/bin/my tool").starts_with("-rwxr-xr-x"), "my tool mode:\n{listing}");
        assert!(line_for("squashfs-root/data/cfg.txt").starts_with("-rw-r--r--"), "cfg mode:\n{listing}");
    }

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn bulk_download_staging_uses_protected_tf1_root_and_survives_library_recover() {
    let root = temp_dir("bulk-dl-stage");
    let (lib, tf1) = make_tf1_library(&root);
    let legacy_lib = Library::new(root.join("legacy-prefix"));

    // Store bulk downloads live under TF1 `apps/.gizlet-staging/store-downloads` when TF1 is
    // active, and fall back to `<prefix>/device/store/downloads` on 3-partition legacy cards.
    let store = Store::new(&lib);
    assert_eq!(store.downloads_dir(), tf1.apps_rw_dir().join(".gizlet-staging/store-downloads"));
    assert_eq!(Store::new(&legacy_lib).downloads_dir(), root.join("legacy-prefix/device/store/downloads"));

    let prefix = root.join("prefix");
    let legacy_prefix = root.join("legacy-prefix");
    // Background downloads: shared jobs stage on TF1 `p4`; private per-profile `save` jobs stay on `p3`.
    assert_eq!(
        gizlet_packages::downloads::bulk_root_for(&prefix, Some(&tf1), true),
        tf1.apps_rw_dir().join(".gizlet-staging/downloads")
    );
    assert_eq!(
        gizlet_packages::downloads::bulk_root_for(&prefix, Some(&tf1), false),
        prefix.join("device/downloads")
    );
    assert_eq!(
        gizlet_packages::downloads::bulk_root_for(&legacy_prefix, None, true),
        legacy_prefix.join("device/downloads")
    );

    // An in-flight resumable download and shared-download staging survive `Library::scan()` (which
    // calls `recover()`) and are never surfaced as installed apps.
    let partial = store.downloads_dir().join("abc123.part");
    fs::create_dir_all(partial.parent().unwrap()).unwrap();
    fs::write(&partial, b"partial-2gib-payload").unwrap();
    let dl_stage = tf1.staging_root().join("downloads/staging/job-1/part");
    fs::create_dir_all(dl_stage.parent().unwrap()).unwrap();
    fs::write(&dl_stage, b"shared-part").unwrap();
    let apps = lib.scan();
    assert!(apps.is_empty(), ".gizlet-staging must not be scanned as an app");
    assert!(partial.is_file(), "resumable Store download must survive Library::scan/recover");
    assert!(dl_stage.is_file(), "in-flight shared download must survive Library::scan/recover");

    // `host_broker` `fs.external` blocks mutations inside `apps/.gizlet-staging` (and `apps.`).
    let vol = Volume {
        id: "tf1".into(),
        mount: tf1.public_root.clone(),
        rw_mount: Some(tf1.rw_root.clone()),
        protected_dirs: vec!["apps".into()],
        read_only: false,
    };
    assert!(vol.is_protected_path(&["apps".into(), ".gizlet-staging".into(), "store-downloads".into()]));
    assert!(vol.is_protected_path(&["apps.".into(), ".gizlet-staging".into(), "downloads".into()]));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn copy_dir_verified_preserves_sibling_migtmp_and_long_filenames() {
    let root = temp_dir("migtmp-sibling");
    let src = root.join("src");
    let dst = root.join("dst");
    fs::create_dir_all(&src).unwrap();

    fs::write(src.join("foo"), b"real-foo").unwrap();
    fs::write(src.join(".foo.migtmp"), b"legitimate-dot-migtmp").unwrap();
    let long_name = "a".repeat(250);
    fs::write(src.join(&long_name), b"long-file-bytes").unwrap();
    fs::write(src.join(".gizlet-migtmp-user"), b"keep-user-file").unwrap();

    let (files, bytes) = gizlet_packages::storage_v2::copy_dir_verified(&src, &dst).unwrap();
    assert_eq!(files, 4);
    assert_eq!(bytes, (b"real-foo".len() + b"legitimate-dot-migtmp".len() + b"long-file-bytes".len() + b"keep-user-file".len()) as u64);
    assert_eq!(fs::read(dst.join("foo")).unwrap(), b"real-foo");
    assert_eq!(fs::read(dst.join(".foo.migtmp")).unwrap(), b"legitimate-dot-migtmp");
    assert_eq!(fs::read(dst.join(&long_name)).unwrap(), b"long-file-bytes");
    assert_eq!(fs::read(dst.join(".gizlet-migtmp-user")).unwrap(), b"keep-user-file");
    assert_eq!(fs::read_dir(&dst).unwrap().count(), 4);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn tf1_apps_readme_syncs_cleanly_fits_exfat_cluster_and_reports_unpack_stages() {
    use gizlet_packages::apps::UnpackStage;
    use gizlet_packages::storage_v2::{
        ensure_tf1_apps_readme, sync_tf1_apps_readme_in, TF1_APPS_README_CONTENT,
        TF1_APPS_README_NAME,
    };

    assert!(
        TF1_APPS_README_CONTENT.len() < 4096,
        "apps/README.md ({} bytes) must fit in one 4 KiB exFAT cluster",
        TF1_APPS_README_CONTENT.len()
    );
    assert!(TF1_APPS_README_CONTENT.contains("GIZLETDATA/apps/"));
    assert!(TF1_APPS_README_CONTENT.contains(".gzl"));
    assert!(TF1_APPS_README_CONTENT.contains("https://gizlet.io/blog/manual-install-tf1-card"));

    let root = temp_dir("apps-readme-progress");
    let (lib, tf1) = make_tf1_library(&root);

    // First call seeds `apps/README.md` with manual install instructions.
    ensure_tf1_apps_readme(&lib);
    let readme_path = tf1.apps_rw_dir().join(TF1_APPS_README_NAME);
    assert_eq!(fs::read_to_string(&readme_path).unwrap(), TF1_APPS_README_CONTENT);

    // Up-to-date sync is a no-op; stale README.md is refreshed while sibling files stay intact.
    assert!(!sync_tf1_apps_readme_in(&tf1.apps_rw_dir()).unwrap());
    let sibling = tf1.apps_rw_dir().join("user-note.txt");
    fs::write(&sibling, "keep-me").unwrap();
    fs::write(&readme_path, "stale readme\n").unwrap();
    assert!(sync_tf1_apps_readme_in(&tf1.apps_rw_dir()).unwrap());
    assert_eq!(fs::read_to_string(&readme_path).unwrap(), TF1_APPS_README_CONTENT);
    assert_eq!(fs::read_to_string(&sibling).unwrap(), "keep-me");
    assert!(lib.scan().is_empty());

    // `install_with_assets_progress` emits `Unpacking` bytes followed by `Finalizing`.
    let payload = vec![b'A'; 300 * 1024];
    let gzl_path = write_native_gzl(
        &root,
        "prog.gzl",
        "dev.example.prog",
        "Prog",
        "1.0.0",
        &[("data/big.bin", &payload, 0o100644)],
    );
    let mut stages = Vec::new();
    let installed = lib
        .install_with_assets_progress(&gzl_path, &[], &mut |st| stages.push(st))
        .unwrap();
    assert_eq!(installed.id(), "dev.example.prog");
    assert!(stages.iter().any(|s| matches!(s, UnpackStage::Unpacking { done, total } if *total >= 300 * 1024 && *done == *total)));
    assert_eq!(stages.last(), Some(&UnpackStage::Finalizing));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn tf1_roms_dir_seeds_once_on_clean_card_and_respects_user_changes() {
    use gizlet_packages::storage_v2::{
        ensure_tf1_roms_dir_once, seed_tf1_roms_dir_once, TF1_ROMS_DIR_NAME, TF1_ROMS_SEEDED_REL,
    };

    // 1. Fresh TF1 (only system/OS metadata dirs): creates `roms/` once and writes sentinel.
    let root = temp_dir("roms-seed-once");
    let (lib, tf1) = make_tf1_library(&root);
    fs::create_dir_all(tf1.rw_root.join("System Volume Information")).unwrap();
    fs::create_dir_all(tf1.rw_root.join("$RECYCLE.BIN")).unwrap();
    fs::create_dir_all(tf1.rw_root.join(".Spotlight-V100")).unwrap();
    let sentinel = lib.prefix().join(TF1_ROMS_SEEDED_REL);

    assert!(seed_tf1_roms_dir_once(&tf1.rw_root, &sentinel).unwrap());
    assert!(tf1.rw_root.join(TF1_ROMS_DIR_NAME).is_dir());
    assert!(sentinel.is_file());

    // 2. Deleting `roms/` after seeding must NOT resurrect it on subsequent boots/OTA runs.
    fs::remove_dir(tf1.rw_root.join(TF1_ROMS_DIR_NAME)).unwrap();
    assert!(!seed_tf1_roms_dir_once(&tf1.rw_root, &sentinel).unwrap());
    ensure_tf1_roms_dir_once(&lib);
    assert!(!tf1.rw_root.join(TF1_ROMS_DIR_NAME).exists());

    // 3. Existing TF1 card that already has a user folder (`Games/`): leaves card untouched
    //    and records the sentinel so future checks short-circuit.
    let root_existing = temp_dir("roms-seed-existing");
    let (lib2, tf1_existing) = make_tf1_library(&root_existing);
    fs::create_dir_all(tf1_existing.rw_root.join("Games/GBA")).unwrap();
    let sentinel2 = lib2.prefix().join(TF1_ROMS_SEEDED_REL);

    assert!(!seed_tf1_roms_dir_once(&tf1_existing.rw_root, &sentinel2).unwrap());
    assert!(!tf1_existing.rw_root.join(TF1_ROMS_DIR_NAME).exists());
    assert!(sentinel2.is_file());

    // 4. Unwritable TF1 mount (read-only error) must NOT write the sentinel so a later
    //    healthy writable boot can still seed `roms/`.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let root_ro = temp_dir("roms-seed-ro");
        let (lib3, tf1_ro) = make_tf1_library(&root_ro);
        let sentinel3 = lib3.prefix().join(TF1_ROMS_SEEDED_REL);
        fs::set_permissions(&tf1_ro.rw_root, fs::Permissions::from_mode(0o555)).unwrap();
        let is_root = unsafe { libc::geteuid() == 0 };
        if !is_root {
            assert!(seed_tf1_roms_dir_once(&tf1_ro.rw_root, &sentinel3).is_err());
            assert!(!sentinel3.exists(), "sentinel must not be recorded when mkdir fails");
        }
        fs::set_permissions(&tf1_ro.rw_root, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(seed_tf1_roms_dir_once(&tf1_ro.rw_root, &sentinel3).unwrap());
        assert!(tf1_ro.rw_root.join(TF1_ROMS_DIR_NAME).is_dir());
        assert!(sentinel3.is_file());
        let _ = fs::remove_dir_all(&root_ro);
    }

    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&root_existing);
}
