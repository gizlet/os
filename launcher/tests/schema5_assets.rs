//! Comprehensive integration tests for Gizlet Schema 5 Asset Slots:
//! 1. Zero automatic disk scanning on install/boot/plug-in; install reads `asset-index.json` only
//! 2. `CompiledRuleTree` O(1) offset / size-gated SHA-256 / Aho-Corasick + globally rarest-anchor
//!    dir matching + `.zip` single-ROM inspection (including GBK names) & zip-bomb rejection
//! 3. UUID-keyed `asset-index.json`, TF2 unplug -> `offline`, same-UUID replug -> instant recovery
//! 4. Index rebuild preserves `manual` & `unpacked` bindings; `unbind` keeps TF2 files untouched
//! 5. Sensitive directory blacklist & symlink (`O_NOFOLLOW`) blocking
//! 6. `.zip` ROM cache extraction (`0644`, single-copy rotation per slot)
//! 7. Hosted DLC single install, `.CHECKSUMS` uninstall, outdated-game `UpdateGameRequired`,
//!    hot-update preserving installed optional DLCs without downloading unchecked ones,
//!    0 B local reuse bypass, and local `asset-rules.json` v2 preservation
//! 8. `GIZLET_LOCAL_ASSETS_JSON` (for `runtime-pm`), `GIZLET_ASSETS_JSON`,
//!    `GIZLET_ASSET_<UPPER_SNAKE>_PATH`, and non-`runtime-pm` `MountPlan` generation

use gizlet_packages::apps::{self, AssetKind, DetectCheck, DetectRule, Library, StringOrVec};
use gizlet_packages::local_assets::{
    self,
    rule_tree::{CompiledRuleTree, RuleSource},
    zip_inspect, AssetRuleEntry, AssetRuleSource, AssetRulesFile, BindingMode, LaunchAssetError,
    MountedVolumes, RULES_SCHEMA_VERSION,
    SlotStatus, VolumeInfo,
};
#[cfg(not(feature = "gizlet-os"))]
use gizlet_packages::store::{self, Channel};
use gizlet_packages::store::Store;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
#[cfg(not(feature = "gizlet-os"))]
use std::io::Read;
use std::io::Write;
#[cfg(not(feature = "gizlet-os"))]
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
#[cfg(not(feature = "gizlet-os"))]
use std::sync::{Arc, Mutex};

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "gizlet-schema5-{name}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in bytes {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xedb8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

type RawZipEntry<'a> = (&'a [u8], &'a [u8], u16, u16, u32, Option<u32>);

/// Builds a ZIP archive with arbitrary raw entry names, flags, modes, method (0=stored, 8=deflate),
/// and optional overridden declared uncompressed size (for zip-bomb testing).
fn make_raw_zip(entries: &[RawZipEntry<'_>]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut cd = Vec::new();
    for &(name, data, flags, method, mode, declared_uncomp) in entries {
        let compressed = if method == 8 {
            let mut enc = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
            enc.write_all(data).unwrap();
            enc.finish().unwrap()
        } else {
            data.to_vec()
        };
        let uncomp = declared_uncomp.unwrap_or(data.len() as u32);
        let crc = crc32(data);
        let local_offset = out.len() as u32;

        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&flags.to_le_bytes());
        out.extend_from_slice(&method.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
        out.extend_from_slice(&uncomp.to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name);
        out.extend_from_slice(&compressed);

        cd.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        cd.extend_from_slice(&0x0314u16.to_le_bytes()); // UNIX
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&flags.to_le_bytes());
        cd.extend_from_slice(&method.to_le_bytes());
        cd.extend_from_slice(&0u32.to_le_bytes());
        cd.extend_from_slice(&crc.to_le_bytes());
        cd.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
        cd.extend_from_slice(&uncomp.to_le_bytes());
        cd.extend_from_slice(&(name.len() as u16).to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&(mode << 16).to_le_bytes());
        cd.extend_from_slice(&local_offset.to_le_bytes());
        cd.extend_from_slice(name);
    }
    let cd_offset = out.len() as u32;
    let cd_size = cd.len() as u32;
    out.extend_from_slice(&cd);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

fn make_zip_with_checksums(files: &[(&str, &[u8], u32)]) -> Vec<u8> {
    let mut sums = String::new();
    let mut entries: Vec<(Vec<u8>, Vec<u8>, u32)> = Vec::new();
    for &(name, data, mode) in files {
        sums.push_str(&format!("{}  {name}\n", sha256_hex(data)));
        entries.push((name.as_bytes().to_vec(), data.to_vec(), mode));
    }
    entries.push((b"CHECKSUMS".to_vec(), sums.into_bytes(), 0o100644));
    let refs: Vec<RawZipEntry<'_>> = entries
        .iter()
        .map(|(n, d, m)| (n.as_slice(), d.as_slice(), 0x800, 0, *m, None))
        .collect();
    make_raw_zip(&refs)
}

fn make_gzla(id: &str, name: &str, mount: &str, files: &[(&str, &[u8])]) -> Vec<u8> {
    let meta = serde_json::json!({ "schema": 1, "id": id, "name": name, "mount": mount })
        .to_string()
        .into_bytes();
    let mut all: Vec<(&str, &[u8], u32)> = vec![("asset.json", &meta, 0o100644)];
    for &(rel, bytes) in files {
        all.push((rel, bytes, 0o100644));
    }
    make_zip_with_checksums(&all)
}

fn make_schema5_gzl(manifest: serde_json::Value) -> Vec<u8> {
    let mb = manifest.to_string().into_bytes();
    let has_runner = manifest.get("runner").is_some();
    if has_runner {
        make_zip_with_checksums(&[("manifest.json", &mb, 0o100644)])
    } else {
        make_zip_with_checksums(&[
            ("manifest.json", &mb, 0o100644),
            ("bin/run", b"#!/bin/sh\necho ok\n", 0o100755),
        ])
    }
}

fn build_gba_rom(title12: &[u8; 12], code4: &[u8; 4], total_len: usize) -> Vec<u8> {
    let mut rom = vec![0xAAu8; total_len.max(0x100)];
    rom[0xA0..0xAC].copy_from_slice(title12);
    rom[0xAC..0xB0].copy_from_slice(code4);
    rom
}

// ── Test 1: Zero automatic disk scanning & cache-only install binding ────────

#[test]
fn zero_auto_scan_and_install_cache_binding() {
    let tmp = TempDir::new("zero-scan");
    let prefix = tmp.0.join("prefix");
    let tf2 = tmp.0.join("tf2");
    let gba_dir = tf2.join("roms/gba");
    fs::create_dir_all(&gba_dir).unwrap();
    let rom_bytes = build_gba_rom(b"CASTLEVANIA2", b"A2CJ", 4096);
    let rom_path = gba_dir.join("aria.gba");
    fs::write(&rom_path, &rom_bytes).unwrap();

    let lib = Library::new(prefix.clone());
    let store = Store::new(&lib);
    let app_id = "io.gizlet.gba-aria";
    let gzl_bytes = make_schema5_gzl(serde_json::json!({
        "schema": 5, "kind": "app", "id": app_id, "name": "Aria of Sorrow",
        "version": "1.0.0", "runtime": 1, "target": apps::device_target(), "tier": "lite",
        "runner": "github.com/gizlet/runtime-retroarch",
        "entry": "rom.gba",
        "assets": [{
            "name": "rom", "kind": "file", "mount": "rom.gba", "download": false, "required": true,
            "detect": [{
                "extensions": [".gba"],
                "checks": [
                    { "offset": 160, "equals": "CASTLEVANIA2" },
                    { "offset": 172, "equals": ["A2CJ", "A2CE"] }
                ]
            }]
        }]
    }));
    let gzl_path = tmp.0.join("aria.gzl");
    fs::write(&gzl_path, &gzl_bytes).unwrap();

    // Install directly (no manual scan has ever been run!).
    // Install MUST NOT traverse `tf2` or create `asset-index.json`.
    lib.install(&gzl_path).unwrap();
    let mounted = MountedVolumes::from_volumes(vec![VolumeInfo {
        key: "uuid:TF2-1111".into(),
        label: "TF2".into(),
        mount_root: tf2.clone(),
    }]);
    local_assets::bind_installed_app_from_cache(&prefix, &lib.get(app_id).unwrap().manifest, &mounted).unwrap();
    assert!(!local_assets::index_path(&prefix).exists(), "install must NEVER auto-scan disk");
    let slots = local_assets::resolve_app_slots(&lib, &lib.get(app_id).unwrap(), &mounted);
    assert_eq!(slots[0].status, SlotStatus::Missing);

    // Now the user explicitly triggers a manual scan.
    let rules = AssetRulesFile::default();
    let summary = local_assets::scan_roots(&lib, &rules, std::slice::from_ref(&tf2), &mounted).unwrap();
    assert_eq!(summary.matches_found, 1);
    assert_eq!(summary.auto_bindings_updated, 1);
    assert!(local_assets::index_path(&prefix).is_file());

    // Now install a SECOND app whose rule was already indexed via store rules BEFORE installing,
    // proving installing an app reads existing `asset-index.json` cache with ZERO disk scan!
    let app2_id = "io.gizlet.gba-aria-alt";
    let mut rules_with_app2 = AssetRulesFile::default();
    rules_with_app2.entries.push(AssetRuleEntry {
        source: AssetRuleSource::External,
        repo: "github.com/gizlet/aria-alt".into(),
        id: app2_id.into(),
        name: "Aria Alt".into(),
        names: BTreeMap::new(),
        asset: "rom".into(),
        kind: AssetKind::File,
        mount: "rom.gba".into(),
        required: true,
        download: false,
        detect: vec![DetectRule {
            extensions: vec![".gba".into()],
            checks: vec![DetectCheck {
                offset: Some(160),
                equals: Some(StringOrVec(vec!["CASTLEVANIA2".into()])),
                ..DetectCheck::default()
            }],
            ..DetectRule::default()
        }],
    });
    local_assets::scan_roots(&lib, &rules_with_app2, std::slice::from_ref(&tf2), &mounted).unwrap();

    let gzl2_bytes = make_schema5_gzl(serde_json::json!({
        "schema": 5, "kind": "app", "id": app2_id, "name": "Aria Alt",
        "version": "1.0.0", "runtime": 1, "target": apps::device_target(), "tier": "lite",
        "entry": "bin/run",
        "assets": [{
            "name": "rom", "kind": "file", "mount": "rom.gba", "download": false, "required": true,
            "detect": [{ "extensions": [".gba"], "checks": [{ "offset": 160, "equals": "CASTLEVANIA2" }] }]
        }]
    }));
    let gzl2_path = tmp.0.join("aria-alt.gzl");
    fs::write(&gzl2_path, &gzl2_bytes).unwrap();
    let app2 = store.install_file(&lib, &gzl2_path).unwrap();
    // Bind from cache using our fixture `mounted` (zero disk traversal).
    let bound = local_assets::bind_installed_app_from_cache(&prefix, &app2.manifest, &mounted).unwrap();
    assert_eq!(bound, 1);
    let slots2 = local_assets::resolve_app_slots(&lib, &app2, &mounted);
    assert!(matches!(slots2[0].status, SlotStatus::Bound { mode: BindingMode::Auto, .. }));
}

// ── Test 2: CompiledRuleTree (O(1) offset/sha256/AC + rarest anchor + .zip) ─

#[test]
fn compiled_rule_tree_and_zip_single_rom_inspection() {
    let tmp = TempDir::new("rule-tree");
    let root = tmp.0.join("tf2");
    fs::create_dir_all(root.join("roms/gba")).unwrap();
    fs::create_dir_all(root.join("roms/nes")).unwrap();
    fs::create_dir_all(root.join("roms/psp")).unwrap();
    fs::create_dir_all(root.join("ports/gtasa_custom/data")).unwrap();
    fs::create_dir_all(root.join("ports/undertale_dir")).unwrap();
    fs::create_dir_all(root.join("ports/balatro_dir")).unwrap();
    fs::create_dir_all(root.join("ports/excluded_dir")).unwrap();

    // 1) Bare GBA ROM (offset table)
    let gba_rom = build_gba_rom(b"CASTLEVANIA2", b"A2CE", 8192);
    let gba_path = root.join("roms/gba/castlevania.gba");
    fs::write(&gba_path, &gba_rom).unwrap();

    // 2) Single-ROM `.zip` with GBK non-UTF-8 Chinese member name & uppercase `.GBA`
    let gbk_rom_name: &[u8] = b"\xb6\xf1\xc4\xa7\xb3\xc7.GBA"; // "恶魔城.GBA" in GBK
    let gba_zip_rom = build_gba_rom(b"CASTLEVANIA2", b"A2CJ", 4096);
    let gba_zip_bytes = make_raw_zip(&[(gbk_rom_name, &gba_zip_rom, 0, 8, 0o100644, None)]);
    let gba_zip_path = root.join("roms/gba/cn_aria.zip");
    fs::write(&gba_zip_path, &gba_zip_bytes).unwrap();
    let zip_before_bytes = fs::read(&gba_zip_path).unwrap();

    // 3) Malicious / unsupported `.zip` files that MUST be rejected safely:
    //    a) encrypted
    let enc_zip = make_raw_zip(&[(b"secret.gba", &gba_zip_rom, 0x01, 0, 0o100644, None)]);
    fs::write(root.join("roms/gba/encrypted.zip"), &enc_zip).unwrap();
    //    b) symlink inside zip
    let sym_zip = make_raw_zip(&[(b"link.gba", b"/etc/passwd", 0, 0, 0o120777, None)]);
    fs::write(root.join("roms/gba/symlink.zip"), &sym_zip).unwrap();
    //    c) nested .zip
    let nested_zip = make_raw_zip(&[(b"inner.zip", b"PK\x05\x06", 0, 0, 0o100644, None)]);
    fs::write(root.join("roms/gba/nested.zip"), &nested_zip).unwrap();
    //    d) multi-ROM .zip (2 .gba files)
    let multi_zip = make_raw_zip(&[
        (b"a.gba", &gba_zip_rom, 0, 0, 0o100644, None),
        (b"b.gba", &gba_zip_rom, 0, 0, 0o100644, None),
    ]);
    fs::write(root.join("roms/gba/multi.zip"), &multi_zip).unwrap();
    //    e) zip-bomb (> 64 MiB declared uncompressed size)
    let bomb_zip = make_raw_zip(&[(b"bomb.gba", &gba_zip_rom, 0, 8, 0o100644, Some(70 * 1024 * 1024))]);
    fs::write(root.join("roms/gba/bomb.zip"), &bomb_zip).unwrap();

    // 4) NES ROM matched by O(1) size-gated SHA-256
    let nes_rom = b"NES\x1aSUPER-MARIO-BROS-PAYLOAD-1234567890";
    let nes_sha = sha256_hex(nes_rom);
    let nes_path = root.join("roms/nes/mario.nes");
    fs::write(&nes_path, nes_rom).unwrap();

    // 5) PSP ISO matched by Aho-Corasick single-pass `contains` inside 64 KiB head buffer
    let mut psp_iso = vec![0u8; 40_000];
    psp_iso[32_800..32_810].copy_from_slice(b"ULJM-05500");
    let psp_path = root.join("roms/psp/mhp2g.iso");
    fs::write(&psp_path, &psp_iso).unwrap();

    // 6) Dir rules: TWO games both have common `data.win`, plus distinct rare anchor files!
    fs::write(root.join("ports/gtasa_custom/data.win"), b"COMMON").unwrap();
    fs::write(root.join("ports/gtasa_custom/data/main.scm"), b"GTA-MAIN").unwrap();
    fs::write(root.join("ports/gtasa_custom/gta_sa_rare.bin"), b"GTA-RARE").unwrap();

    fs::write(root.join("ports/undertale_dir/data.win"), b"COMMON").unwrap();
    fs::write(root.join("ports/undertale_dir/mus_megalovania.ogg"), b"SANS").unwrap();

    // Excluded dir (contains forbidden marker)
    fs::write(root.join("ports/excluded_dir/data.win"), b"COMMON").unwrap();
    fs::write(root.join("ports/excluded_dir/mus_megalovania.ogg"), b"SANS").unwrap();
    fs::write(root.join("ports/excluded_dir/demo.flag"), b"DEMO").unwrap();

    // Balatro.exe with `zip_entries` check
    let balatro_zip = make_raw_zip(&[
        (b"main.lua", b"print('hi')", 0x800, 0, 0o100644, None),
        (b"game.lua", b"return {}", 0x800, 0, 0o100644, None),
    ]);
    fs::write(root.join("ports/balatro_dir/Balatro.exe"), &balatro_zip).unwrap();

    let sources = vec![
        RuleSource {
            app_id: "io.gizlet.aria".into(),
            asset_name: "rom".into(),
            kind: AssetKind::File,
            rule_index: 0,
            rule: DetectRule {
                extensions: vec![".gba".into()],
                checks: vec![
                    DetectCheck { offset: Some(160), equals: Some(StringOrVec(vec!["CASTLEVANIA2".into()])), ..DetectCheck::default() },
                    DetectCheck { offset: Some(172), equals: Some(StringOrVec(vec!["A2CJ".into(), "A2CE".into()])), ..DetectCheck::default() },
                ],
                ..DetectRule::default()
            },
            mount: String::new(),
        },
        // Multi-match: second app matching the same GBA ROM!
        RuleSource {
            app_id: "io.gizlet.aria-plus".into(),
            asset_name: "rom".into(),
            kind: AssetKind::File,
            rule_index: 0,
            rule: DetectRule {
                extensions: vec![".gba".into()],
                checks: vec![DetectCheck { offset: Some(160), equals: Some(StringOrVec(vec!["CASTLEVANIA2".into()])), ..DetectCheck::default() }],
                ..DetectRule::default()
            },
            mount: String::new(),
        },
        RuleSource {
            app_id: "io.gizlet.mario".into(),
            asset_name: "rom".into(),
            kind: AssetKind::File,
            rule_index: 0,
            rule: DetectRule {
                extensions: vec![".nes".into()],
                sha256: vec![nes_sha],
                checks: vec![DetectCheck { min_bytes: Some(nes_rom.len() as u64), max_bytes: Some(nes_rom.len() as u64), ..DetectCheck::default() }],
                ..DetectRule::default()
            },
            mount: String::new(),
        },
        RuleSource {
            app_id: "io.gizlet.mhp2g".into(),
            asset_name: "iso".into(),
            kind: AssetKind::File,
            rule_index: 0,
            rule: DetectRule {
                extensions: vec![".iso".into()],
                checks: vec![DetectCheck {
                    contains: Some(StringOrVec(vec!["ULJM-05500".into(), "NPJH50624".into()])),
                    head_bytes: Some(65_536),
                    ..DetectCheck::default()
                }],
                ..DetectRule::default()
            },
            mount: String::new(),
        },
        RuleSource {
            app_id: "io.gizlet.gtasa".into(),
            asset_name: "gamedata".into(),
            kind: AssetKind::Dir,
            rule_index: 0,
            rule: DetectRule {
                files: vec!["data.win".into(), "data/main.scm".into(), "gta_sa_rare.bin".into()],
                root: "data".into(),
                ..DetectRule::default()
            },
            mount: String::new(),
        },
        RuleSource {
            app_id: "io.gizlet.undertale".into(),
            asset_name: "gamedata".into(),
            kind: AssetKind::Dir,
            rule_index: 0,
            rule: DetectRule {
                files: vec!["data.win".into(), "mus_megalovania.ogg".into()],
                exclude: vec!["demo.flag".into()],
                ..DetectRule::default()
            },
            mount: String::new(),
        },
        RuleSource {
            app_id: "io.gizlet.balatro".into(),
            asset_name: "gamedata".into(),
            kind: AssetKind::Dir,
            rule_index: 0,
            rule: DetectRule {
                files: vec!["Balatro.exe".into()],
                checks: vec![DetectCheck {
                    file: Some("Balatro.exe".into()),
                    zip_entries: vec!["main.lua".into(), "game.lua".into()],
                    ..DetectCheck::default()
                }],
                ..DetectRule::default()
            },
            mount: String::new(),
        },
    ];

    let tree = CompiledRuleTree::compile(sources);
    let (matches, stats) = tree.scan_root(&root).unwrap();
    assert!(stats.zips_inspected >= 6);

    // GBA bare + GBK `.zip` both matched, malicious zips rejected, and `.zip` untouched!
    let aria_hits = &matches["io.gizlet.aria"]["rom"];
    assert_eq!(aria_hits.len(), 2, "expected bare .gba + valid GBK .zip only: {aria_hits:?}");
    let zip_hit = aria_hits.iter().find(|m| m.zip_entry.is_some()).expect("GBK zip hit");
    assert_eq!(zip_hit.zip_entry.as_deref(), Some("恶魔城.GBA"), "GBK member name must decode cleanly");
    assert!(zip_hit.zip_entry_b64.is_some(), "GBK non-UTF-8 entry must store raw base64");
    assert_eq!(fs::read(&gba_zip_path).unwrap(), zip_before_bytes, "TF2 .zip must never be mutated");
    // Verify extraction works both with raw `zip_entry_b64` and with legacy pre-OTA lossy `zip_entry` (no `b64`).
    let cache_lib = Library::new(tmp.0.join("gbk-cache-prefix"));
    let cached_b64 = local_assets::ensure_zip_rom_cached(
        &cache_lib,
        "io.gizlet.aria",
        "rom",
        &gba_zip_path,
        zip_hit.zip_entry.as_deref().unwrap(),
        zip_hit.zip_entry_b64.as_deref(),
    )
    .expect("extract GBK entry via zip_entry_b64");
    assert_eq!(fs::read(&cached_b64).unwrap(), gba_zip_rom);
    let legacy_lossy = String::from_utf8_lossy(gbk_rom_name).into_owned();
    let cached_legacy = local_assets::ensure_zip_rom_cached(
        &cache_lib,
        "io.gizlet.aria",
        "rom-legacy",
        &gba_zip_path,
        &legacy_lossy,
        None,
    )
    .expect("extract GBK entry via legacy pre-OTA lossy zip_entry fallback");
    assert_eq!(fs::read(&cached_legacy).unwrap(), gba_zip_rom);
    // Multi-match: same paths also matched `io.gizlet.aria-plus`!
    assert_eq!(matches["io.gizlet.aria-plus"]["rom"].len(), 2);

    // NES size-gated SHA-256 + PSP Aho-Corasick hits
    assert_eq!(matches["io.gizlet.mario"]["rom"].len(), 1);
    assert_eq!(matches["io.gizlet.mhp2g"]["iso"].len(), 1);

    // Dir matches: GTA SA resolves `root: "data"`, Undertale skips `excluded_dir`, Balatro checks `zip_entries`
    assert_eq!(matches["io.gizlet.gtasa"]["gamedata"].len(), 1);
    assert_eq!(matches["io.gizlet.gtasa"]["gamedata"][0].root, "data");
    assert_eq!(matches["io.gizlet.undertale"]["gamedata"].len(), 1);
    assert!(matches["io.gizlet.undertale"]["gamedata"][0].path.ends_with("undertale_dir"));
    assert_eq!(matches["io.gizlet.balatro"]["gamedata"].len(), 1);
}

// ── Test 3: UUID-keyed index, unplug -> Offline, same-UUID replug -> instant ─

#[test]
fn uuid_volume_offline_and_instant_replug_recovery() {
    let tmp = TempDir::new("uuid-offline");
    let prefix = tmp.0.join("prefix");
    let tf2_mount1 = tmp.0.join("media_tf2_a");
    let game_dir = tf2_mount1.join("ports/gtasa");
    fs::create_dir_all(&game_dir).unwrap();
    fs::write(game_dir.join("main.scm"), b"GTA").unwrap();

    let lib = Library::new(prefix.clone());
    let app_id = "io.gizlet.gtasa";
    let gzl = make_schema5_gzl(serde_json::json!({
        "schema": 5, "kind": "app", "id": app_id, "name": "GTA SA",
        "version": "1.0.0", "runtime": 1, "target": apps::device_target(), "tier": "lite",
        "entry": "bin/run",
        "assets": [{
            "name": "gamedata", "kind": "dir", "mount": "gamedata", "download": false, "required": true,
            "detect": [{ "files": ["main.scm"] }]
        }]
    }));
    let gzl_path = tmp.0.join("gtasa.gzl");
    fs::write(&gzl_path, &gzl).unwrap();
    let app = lib.install(&gzl_path).unwrap();

    let vol_a = VolumeInfo {
        key: "uuid:AABB-CCDD".into(),
        label: "TF2-A".into(),
        mount_root: fs::canonicalize(&tf2_mount1).unwrap(),
    };
    let mounted_a = MountedVolumes::from_volumes(vec![vol_a.clone()]);
    local_assets::scan_roots(&lib, &AssetRulesFile::default(), std::slice::from_ref(&tf2_mount1), &mounted_a).unwrap();

    let index = local_assets::load_index(&prefix);
    assert!(index.volumes.contains_key("uuid:AABB-CCDD"), "index must be keyed by volume UUID");
    assert!(local_assets::check_launch_readiness(&lib, &app, &mounted_a).is_ok());

    // Unplug TF2 -> Offline!
    let unplugged = MountedVolumes::from_volumes(vec![]);
    let slots_off = local_assets::resolve_app_slots(&lib, &app, &unplugged);
    assert!(matches!(
        &slots_off[0].status,
        SlotStatus::Offline { volume, volume_label, .. } if volume == "uuid:AABB-CCDD" && volume_label == "TF2-A"
    ));
    assert!(matches!(
        local_assets::check_launch_readiness(&lib, &app, &unplugged),
        Err(LaunchAssetError::VolumeOffline { ref volume, .. }) if volume == "uuid:AABB-CCDD"
    ));

    // Insert a DIFFERENT card UUID -> still Offline (NO auto-scan!).
    let other_card = tmp.0.join("media_tf2_other");
    fs::create_dir_all(&other_card).unwrap();
    let mounted_other = MountedVolumes::from_volumes(vec![VolumeInfo {
        key: "uuid:9999-8888".into(),
        label: "OTHER".into(),
        mount_root: fs::canonicalize(&other_card).unwrap(),
    }]);
    assert!(matches!(
        local_assets::resolve_app_slots(&lib, &app, &mounted_other)[0].status,
        SlotStatus::Offline { .. }
    ));

    // Reinsert the SAME UUID card (even at a relocated mountpoint!) -> instant recovery, 0 scan!
    let tf2_mount2 = tmp.0.join("media_tf2_relocated");
    fs::rename(&tf2_mount1, &tf2_mount2).unwrap();
    let mounted_replugged = MountedVolumes::from_volumes(vec![VolumeInfo {
        key: "uuid:AABB-CCDD".into(),
        label: "TF2-A".into(),
        mount_root: fs::canonicalize(&tf2_mount2).unwrap(),
    }]);
    let slots_back = local_assets::resolve_app_slots(&lib, &app, &mounted_replugged);
    assert!(matches!(slots_back[0].status, SlotStatus::Bound { mode: BindingMode::Auto, .. }));
    assert!(local_assets::check_launch_readiness(&lib, &app, &mounted_replugged).is_ok());
}

#[test]
fn usb_and_tf2_share_a_library_but_can_be_reindexed_independently() {
    let tmp = TempDir::new("usb-tf2");
    let prefix = tmp.0.join("prefix");
    let lib = Library::new(prefix.clone());
    let mut volumes = Vec::new();
    for (name, key) in [("tf2", "uuid:TF2"), ("usb-sda1", "uuid:USB")] {
        let dir = tmp.0.join(name);
        fs::create_dir_all(dir.join("ROMs")).unwrap();
        fs::write(dir.join("ROMs/game.gba"), name).unwrap();
        volumes.push(VolumeInfo {
            key: key.into(), label: name.into(), mount_root: fs::canonicalize(dir).unwrap(),
        });
    }
    let roots: Vec<_> = volumes.iter().map(|v| v.mount_root.clone()).collect();
    let mounted = MountedVolumes::from_volumes(volumes.clone());
    let scan = |roots: &[PathBuf]| {
        local_assets::scan_roots(&lib, &AssetRulesFile::default(), roots, &mounted).unwrap();
    };
    scan(&roots);
    let index = || local_assets::load_index(&prefix);
    assert_eq!(index().volumes.len(), 2);
    let cache = |key| local_assets::file_index::file_index_path(&prefix, key);
    let original_tf = fs::read(cache("uuid:TF2")).unwrap();
    fs::write(roots[1].join("ROMs/second.gba"), b"second").unwrap();
    scan(&roots[1..]);
    assert_eq!(index().volumes["uuid:USB"].indexed_files, 2);
    assert_eq!(index().volumes["uuid:TF2"].indexed_files, 1);
    assert_eq!(fs::read(cache("uuid:TF2")).unwrap(), original_tf);
    let old_root = volumes[1].mount_root.clone();
    let new_root = old_root.with_file_name("usb-sdb1");
    fs::rename(&old_root, &new_root).unwrap();
    volumes[1].mount_root = new_root.clone();
    let relocated = MountedVolumes::from_volumes(volumes);
    assert_eq!(relocated.resolve_bound_path(Some("uuid:USB"), old_root.to_str(),
        old_root.join("ROMs/second.gba").to_str().unwrap()), Some(new_root.join("ROMs/second.gba")));
    assert_eq!(fs::read_dir(&new_root).unwrap().count(), 1, "cache stays off the drive");

    // A game installed while the drive is on a different port must keep
    // following its UUID, even if another disk takes over the path at install.
    let package = tmp.0.join("usb-test.gzl");
    let id = "io.gizlet.usb-test";
    fs::write(&package, make_schema5_gzl(serde_json::json!({
        "schema": 5, "kind": "app", "id": id, "name": "USB Test",
        "version": "1.0.0", "runtime": 1, "target": apps::device_target(), "tier": "lite",
        "entry": "bin/run",
        "assets": [{
            "name": "roms", "kind": "dir", "mount": "assets", "download": false, "required": true,
            "detect": [{ "files": ["second.gba"] }]
        }]
    }))).unwrap();
    let spec = serde_json::from_value(serde_json::json!({
        "name": "roms", "kind": "dir", "mount": "assets", "required": true, "download": false,
        "detect": [{"files": ["second.gba"]}]
    })).unwrap();
    let preview = local_assets::probe_store_package_readiness(
        &prefix, id, "USB Test", &BTreeMap::new(), &[spec], &relocated, "en",
        &std::sync::atomic::AtomicBool::new(false),
    );
    assert!(matches!(preview, Some(local_assets::StoreAssetReadiness::Ready { volume_label })
        if volume_label == "usb-sda1"));
    assert!(!index().volumes["uuid:USB"].matches.contains_key(id), "preview must not write the index");
    let app = lib.install(&package).unwrap();
    assert_eq!(local_assets::bind_installed_app_from_cache(&prefix, &app.manifest, &relocated).unwrap(), 1);
    let bindings = local_assets::load_bindings(&prefix);
    let binding = &bindings.apps[id]["roms"];
    let resolve = |m: &MountedVolumes| {
        m.resolve_bound_path(binding.volume.as_deref(), binding.volume_root.as_deref(), &binding.path).unwrap()
    };
    assert_eq!(resolve(&relocated), new_root.join("ROMs"));
    fs::rename(&new_root, &old_root).unwrap();
    fs::create_dir_all(new_root.join("ROMs")).unwrap();
    fs::write(new_root.join("ROMs/second.gba"), b"unrelated").unwrap();
    assert_eq!(resolve(&mounted), old_root.join("ROMs"));
    assert_eq!(fs::read(resolve(&mounted).join("second.gba")).unwrap(), b"second");
}

// ── Test 4: Rebuild preserves manual/unpacked; unbind keeps TF2 files ───────

#[test]
fn rebuild_preserves_manual_and_unpacked_and_unbind_safety() {
    let tmp = TempDir::new("preserve-bindings");
    let prefix = tmp.0.join("prefix");
    let tf2 = tmp.0.join("tf2");
    let manual_dir = tf2.join("custom_a");
    let auto_dir = tf2.join("auto_c");
    fs::create_dir_all(&manual_dir).unwrap();
    fs::create_dir_all(&auto_dir).unwrap();
    fs::write(manual_dir.join("a.dat"), b"MANUAL-A").unwrap();
    fs::write(auto_dir.join("c.dat"), b"AUTO-C").unwrap();

    let import_zip = tmp.0.join("import_b.zip");
    fs::write(
        &import_zip,
        make_raw_zip(&[(b"b.dat", b"UNPACKED-B", 0x800, 0, 0o100644, None)]),
    )
    .unwrap();

    let lib = Library::new(prefix.clone());
    let app_id = "io.gizlet.multi-slot";
    let gzl = make_schema5_gzl(serde_json::json!({
        "schema": 5, "kind": "app", "id": app_id, "name": "Multi Slot",
        "version": "1.0.0", "runtime": 1, "target": apps::device_target(), "tier": "lite",
        "entry": "bin/run",
        "assets": [
            { "name": "slot-a", "kind": "dir", "mount": "a", "download": false, "required": false, "detect": [{ "files": ["a.dat"] }] },
            { "name": "slot-b", "kind": "dir", "mount": "b", "download": false, "required": false, "detect": [{ "files": ["b.dat"] }] },
            { "name": "slot-c", "kind": "dir", "mount": "c", "download": false, "required": false, "detect": [{ "files": ["c.dat"] }] }
        ]
    }));
    let gzl_path = tmp.0.join("multi.gzl");
    fs::write(&gzl_path, &gzl).unwrap();
    lib.install(&gzl_path).unwrap();

    let mounted = MountedVolumes::from_volumes(vec![VolumeInfo {
        key: "uuid:TF2-KEEP".into(),
        label: "TF2".into(),
        mount_root: fs::canonicalize(&tf2).unwrap(),
    }]);

    // Bind slot-a manually, import slot-b into user-assets, and auto-bind slot-c via scan.
    local_assets::manual_bind(&lib, app_id, "slot-a", &manual_dir, &mounted).unwrap();
    let (unpacked_b, files, _) = local_assets::import_archive(&lib, app_id, "slot-b", &import_zip).unwrap();
    assert_eq!(files, 1);
    assert_eq!(unpacked_b.mode, BindingMode::Unpacked);
    assert!(Path::new(&unpacked_b.path).join("b.dat").is_file());

    local_assets::scan_roots(&lib, &AssetRulesFile::default(), std::slice::from_ref(&tf2), &mounted).unwrap();
    let b1 = local_assets::load_bindings(&prefix);
    assert_eq!(b1.apps[app_id]["slot-a"].mode, BindingMode::Manual);
    assert_eq!(b1.apps[app_id]["slot-b"].mode, BindingMode::Unpacked);
    assert_eq!(b1.apps[app_id]["slot-c"].mode, BindingMode::Auto);

    // Add a competing dir for slot-a, remove auto_c, then rebuild index!
    fs::create_dir_all(tf2.join("other_a")).unwrap();
    fs::write(tf2.join("other_a/a.dat"), b"COMPETING").unwrap();
    fs::remove_dir_all(&auto_dir).unwrap();

    let summary = local_assets::scan_roots(&lib, &AssetRulesFile::default(), std::slice::from_ref(&tf2), &mounted).unwrap();
    assert_eq!(summary.protected_bindings_preserved, 2);
    let b2 = local_assets::load_bindings(&prefix);
    assert_eq!(b2.apps[app_id]["slot-a"].mode, BindingMode::Manual);
    assert_eq!(b2.apps[app_id]["slot-a"].path, fs::canonicalize(&manual_dir).unwrap().to_string_lossy());
    assert_eq!(b2.apps[app_id]["slot-b"].mode, BindingMode::Unpacked);
    assert!(!b2.apps[app_id].contains_key("slot-c"), "stale auto binding must be pruned");

    // Unbinding Manual MUST NOT delete TF2 files; unbinding Unpacked deletes `device/user-assets/` copy.
    local_assets::unbind(&lib, app_id, "slot-a").unwrap();
    assert!(manual_dir.join("a.dat").is_file(), "unbind must NEVER delete external TF2 files");
    local_assets::unbind(&lib, app_id, "slot-b").unwrap();
    assert!(!lib.user_asset_dir(app_id, "slot-b").exists(), "unbinding unpacked deletes internal copy");
}

// ── Test 5: Sensitive directory blacklist & symlink blocking ────────────────

#[test]
fn security_blacklist_and_symlink_blocking() {
    let tmp = TempDir::new("sec");
    let root = tmp.0.join("root");
    fs::create_dir_all(root.join(".ssh")).unwrap();
    fs::create_dir_all(root.join(".git")).unwrap();
    fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
    fs::create_dir_all(root.join("real_game")).unwrap();
    fs::write(root.join(".ssh/main.scm"), b"SECRET").unwrap();
    fs::write(root.join(".git/main.scm"), b"GIT").unwrap();
    fs::write(root.join("node_modules/pkg/main.scm"), b"NPM").unwrap();
    fs::write(root.join("real_game/main.scm"), b"LEGIT").unwrap();

    #[cfg(unix)]
    {
        let outside = tmp.0.join("outside_secret");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("main.scm"), b"OUTSIDE").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("sym_game")).unwrap();
        std::os::unix::fs::symlink(root.join("real_game/main.scm"), root.join("sym_file.gba")).unwrap();

        assert!(local_assets::validate_manual_path(&root.join("sym_game"), AssetKind::Dir).is_err());
        assert!(local_assets::validate_manual_path(&root.join("sym_file.gba"), AssetKind::File).is_err());
    }

    for forbidden in ["/", "/etc", "/System", "/proc", "/dev", "/usr", "/root"] {
        assert!(
            local_assets::is_forbidden_path(Path::new(forbidden), false),
            "{forbidden} must be forbidden"
        );
    }
    assert!(local_assets::validate_manual_path(&root.join(".ssh"), AssetKind::Dir).is_err());
    assert!(local_assets::validate_manual_path(&root.join(".git"), AssetKind::Dir).is_err());
    assert!(local_assets::validate_manual_path(&root.join("node_modules"), AssetKind::Dir).is_err());
    // Gizlet OS `/home` layout: `/home` itself and sensitive subdirs like `/home/.ssh` are
    // blocked, while direct children (`/home/game.gba`, `/home/GameData`) are allowed.
    assert!(local_assets::is_forbidden_path(Path::new("/home"), false));
    assert!(!local_assets::is_forbidden_path(Path::new("/home/game.gba"), false));
    assert!(!local_assets::is_forbidden_path(Path::new("/home/GameData"), false));
    assert!(local_assets::is_forbidden_path(Path::new("/home/.ssh"), false));
    assert!(local_assets::is_forbidden_path(Path::new("/Users/alice"), false));
    assert!(local_assets::is_forbidden_path(Path::new("/tmp/foo/.gnupg/bar"), false));
    assert!(local_assets::is_forbidden_path(Path::new("/tmp/foo/.aws/creds"), false));
    assert!(local_assets::is_forbidden_path(Path::new("/tmp/foo/.kube/config"), false));
    assert!(local_assets::is_forbidden_path(Path::new("/tmp/foo/$Recycle.Bin/x"), false));

    // Scanner skips `.ssh`, `.git`, `node_modules`, and symlinks -> ONLY `real_game` matches!
    let tree = CompiledRuleTree::compile(vec![RuleSource {
        app_id: "io.gizlet.sec".into(),
        asset_name: "gamedata".into(),
        kind: AssetKind::Dir,
        rule_index: 0,
        rule: DetectRule { files: vec!["main.scm".into()], ..DetectRule::default() },
        mount: String::new(),
    }]);
    let (matches, _) = tree.scan_root(&root).unwrap();
    let hits = &matches["io.gizlet.sec"]["gamedata"];
    assert_eq!(hits.len(), 1, "only real_game should match: {hits:?}");
    assert!(hits[0].path.ends_with("real_game"));
}

// ── Test 6: `.zip` ROM cache extraction & single-copy rotation ──────────────

#[test]
fn zip_rom_cache_extraction_and_single_copy_rotation() {
    let tmp = TempDir::new("rom-cache");
    let lib = Library::new(tmp.0.join("prefix"));
    let app_id = "io.gizlet.gba-cache";
    let gbk_name: &[u8] = b"\xb6\xf1\xc4\xa7\xb3\xc7.gba";
    let rom_v1 = build_gba_rom(b"CASTLEVANIA2", b"A2CJ", 2048);
    let zip_path = tmp.0.join("game.zip");
    fs::write(&zip_path, make_raw_zip(&[(gbk_name, &rom_v1, 0, 8, 0o100644, None)])).unwrap();

    let display = String::from_utf8_lossy(gbk_name).into_owned();
    let b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, gbk_name);

    let cached1 = local_assets::ensure_zip_rom_cached(&lib, app_id, "rom", &zip_path, &display, Some(&b64)).unwrap();
    assert_eq!(fs::read(&cached1).unwrap(), rom_v1);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&cached1).unwrap().permissions().mode() & 0o777, 0o644);
    }

    // Re-calling with unchanged zip reuses the exact cached path.
    let cached1_again = local_assets::ensure_zip_rom_cached(&lib, app_id, "rom", &zip_path, &display, Some(&b64)).unwrap();
    assert_eq!(cached1_again, cached1);

    // Updating the zip replaces the cached ROM and rotates out the old file (only 1 copy kept).
    let rom_v2 = build_gba_rom(b"CASTLEVANIA2", b"A2CE", 4096);
    fs::write(&zip_path, make_raw_zip(&[(gbk_name, &rom_v2, 0, 8, 0o100644, None)])).unwrap();
    let cached2 = local_assets::ensure_zip_rom_cached(&lib, app_id, "rom", &zip_path, &display, Some(&b64)).unwrap();
    assert_ne!(cached2, cached1);
    assert_eq!(fs::read(&cached2).unwrap(), rom_v2);
    assert!(!cached1.exists(), "old cache entry for the slot must be pruned");
    let entries: Vec<_> = fs::read_dir(lib.rom_cache_dir(app_id)).unwrap().flatten().collect();
    assert_eq!(entries.len(), 1);
    let _ = zip_inspect::MAX_ZIP_ROM_BYTES;
}

// ── Test 7: Full Store Schema 5 DLC lifecycle & 0 B local bypass ────────────

#[cfg(not(feature = "gizlet-os"))]
struct MockReq {
    method: String,
    path: String,
    body: String,
}

#[cfg(not(feature = "gizlet-os"))]
struct MockResp {
    status: u16,
    etag: Option<String>,
    body: Vec<u8>,
}

#[cfg(not(feature = "gizlet-os"))]
fn spawn_mock_server<F>(handler: F) -> String
where
    F: Fn(&MockReq) -> MockResp + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handler = Arc::new(handler);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let h = Arc::clone(&handler);
            std::thread::spawn(move || {
                let mut stream = stream;
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let header_end = loop {
                    let Ok(n) = stream.read(&mut tmp) else { return };
                    if n == 0 { return; }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break pos + 4;
                    }
                };
                let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
                let mut lines = head.lines();
                let first = lines.next().unwrap_or("");
                let mut parts = first.split_whitespace();
                let method = parts.next().unwrap_or("GET").to_string();
                let path = parts.next().unwrap_or("/").to_string();
                let mut content_len = 0usize;
                for line in lines {
                    if let Some((k, v)) = line.split_once(':') {
                        if k.eq_ignore_ascii_case("content-length") {
                            content_len = v.trim().parse().unwrap_or(0);
                        }
                    }
                }
                while buf.len() < header_end + content_len {
                    let Ok(n) = stream.read(&mut tmp) else { break };
                    if n == 0 { break; }
                    buf.extend_from_slice(&tmp[..n]);
                }
                let body = String::from_utf8_lossy(&buf[header_end..buf.len().min(header_end + content_len)]).into_owned();
                let req = MockReq { method, path, body };
                let resp = h(&req);
                let reason = match resp.status {
                    200 => "OK",
                    304 => "Not Modified",
                    404 => "Not Found",
                    410 => "Gone",
                    _ => "Error",
                };
                let mut hdr = format!(
                    "HTTP/1.1 {} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n",
                    resp.status,
                    resp.body.len()
                );
                if let Some(etag) = resp.etag {
                    hdr.push_str(&format!("ETag: {etag}\r\n"));
                }
                hdr.push_str("\r\n");
                let _ = stream.write_all(hdr.as_bytes());
                let _ = stream.write_all(&resp.body);
            });
        }
    });
    format!("http://{addr}")
}

#[cfg(not(feature = "gizlet-os"))]
#[test]
fn store_schema5_dlc_lifecycle_etag_and_local_bypass() {
    let tmp = TempDir::new("store-dlc");
    let prefix = tmp.0.join("prefix");
    let id = "io.gizlet.rpg-dlc";
    let bypass_id = "io.gizlet.local-reuse";

    let base_v1 = make_gzla(id, "base", "data", &[("world.pak", b"WORLD-V1")]);
    let voice_v1 = make_gzla(id, "zh-voice", "voice/zh", &[("v.ogg", b"VOICE-V1")]);
    let voice_v2 = make_gzla(id, "zh-voice", "voice/zh", &[("v.ogg", b"VOICE-V2")]);
    let hd_v1 = make_gzla(id, "hd-tex", "hd", &[("t.bin", b"HD-V1")]);
    let hd_v2 = make_gzla(id, "hd-tex", "hd", &[("t.bin", b"HD-V2-NEW")]);

    let make_manifest = |ver: &str, voice: &[u8], hd: &[u8]| {
        serde_json::json!({
            "schema": 5, "kind": "app", "id": id, "name": "RPG DLC",
            "version": ver, "runtime": 1, "target": apps::device_target(), "tier": "lite",
            "entry": "bin/run",
            "assets": [
                {
                    "name": "base", "mount": "data", "download": true, "required": true,
                    "size": base_v1.len(), "sha256": sha256_hex(&base_v1)
                },
                {
                    "name": "zh-voice", "mount": "voice/zh", "download": true, "required": false,
                    "title": "Chinese Voice", "titles": { "zh-CN": "中文语音" },
                    "size": voice.len(), "sha256": sha256_hex(voice)
                },
                {
                    "name": "hd-tex", "mount": "hd", "download": true, "required": false,
                    "title": "HD Pack",
                    "size": hd.len(), "sha256": sha256_hex(hd)
                },
                {
                    "name": "custom-mod", "kind": "dir", "mount": "mods", "download": false, "required": false
                }
            ]
        })
    };
    let gzl_v1 = make_schema5_gzl(make_manifest("1.0.0", &voice_v1, &hd_v1));
    let gzl_v2 = make_schema5_gzl(make_manifest("1.1.0", &voice_v2, &hd_v1));

    // App #2: required hosted slot with local detect rule -> 0 B bypass when local data exists!
    let bypass_gzla = make_gzla(bypass_id, "gamedata", "game", &[("a.bin", b"HOSTED")]);
    let bypass_gzl = make_schema5_gzl(serde_json::json!({
        "schema": 5, "kind": "app", "id": bypass_id, "name": "Bypass App",
        "version": "1.0.0", "runtime": 1, "target": apps::device_target(), "tier": "lite",
        "entry": "bin/run",
        "assets": [{
            "name": "gamedata", "kind": "dir", "mount": "game", "download": true, "required": true,
            "size": bypass_gzla.len(), "sha256": sha256_hex(&bypass_gzla),
            "detect": [{ "files": ["local.dat"] }]
        }]
    }));

    let phase = Arc::new(AtomicUsize::new(1));
    let base_hits = Arc::new(AtomicUsize::new(0));
    let voice_hits = Arc::new(AtomicUsize::new(0));
    let hd_hits = Arc::new(AtomicUsize::new(0));
    let bypass_gzla_hits = Arc::new(AtomicUsize::new(0));
    let seen_paths = Arc::new(Mutex::new(Vec::<String>::new()));

    let server_url = {
        let phase = Arc::clone(&phase);
        let base_hits = Arc::clone(&base_hits);
        let voice_hits = Arc::clone(&voice_hits);
        let hd_hits = Arc::clone(&hd_hits);
        let bypass_gzla_hits = Arc::clone(&bypass_gzla_hits);
        let seen_paths = Arc::clone(&seen_paths);
        let gzl_v1 = gzl_v1.clone();
        let gzl_v2 = gzl_v2.clone();
        let base_v1 = base_v1.clone();
        let voice_v1 = voice_v1.clone();
        let voice_v2 = voice_v2.clone();
        let hd_v1 = hd_v1.clone();
        let hd_v2 = hd_v2.clone();
        let bypass_gzl = bypass_gzl.clone();
        let bypass_gzla = bypass_gzla.clone();
        spawn_mock_server(move |req| {
            seen_paths.lock().unwrap().push(format!("{} {}", req.method, req.path));
            let path_only = req.path.split('?').next().unwrap_or(&req.path);
            let cur_phase = phase.load(Ordering::SeqCst);
            match (req.method.as_str(), path_only) {
                ("GET", "/api/v1/gizlets/github.com/gizlet/rpg-dlc/install") => {
                    assert!(req.path.contains("split=2"), "install must send split=2: {}", req.path);
                    let (ver, gzl, voice, voice_url, hd, hd_url) = match cur_phase {
                        1 => ("1.0.0", &gzl_v1, &voice_v1, "/dl/voice-v1.gzla", &hd_v1, "/dl/hd-v1.gzla"),
                        2 => ("1.1.0", &gzl_v2, &voice_v2, "/dl/voice-v2.gzla", &hd_v1, "/dl/hd-v1.gzla"),
                        _ => ("2.0.0", &gzl_v2, &voice_v2, "/dl/voice-v2.gzla", &hd_v2, "/dl/hd-v2.gzla"),
                    };
                    let body = serde_json::json!({
                        "repo": "github.com/gizlet/rpg-dlc",
                        "repository_id": 9001,
                        "id": id,
                        "name": "RPG DLC",
                        "kind": "app",
                        "version": ver,
                        "tag": format!("v{ver}"),
                        "package": {
                            "file": format!("rpg-{ver}.gzl"),
                            "target": apps::device_target(),
                            "tier": "lite",
                            "size": gzl.len(),
                            "sha256": sha256_hex(gzl),
                            "url": format!("/dl/rpg-{ver}.gzl"),
                            "assets": [
                                { "name": "base", "mount": "data", "download": true, "required": true, "file": "base.gzla", "size": base_v1.len(), "sha256": sha256_hex(&base_v1), "url": "/dl/base.gzla" },
                                { "name": "zh-voice", "mount": "voice/zh", "download": true, "required": false, "file": "voice.gzla", "size": voice.len(), "sha256": sha256_hex(voice), "url": voice_url },
                                { "name": "hd-tex", "mount": "hd", "download": true, "required": false, "file": "hd.gzla", "size": hd.len(), "sha256": sha256_hex(hd), "url": hd_url },
                                { "name": "custom-mod", "kind": "dir", "mount": "mods", "download": false, "required": false }
                            ]
                        }
                    })
                    .to_string()
                    .into_bytes();
                    MockResp { status: 200, etag: None, body }
                }
                ("GET", "/api/v1/gizlets/github.com/gizlet/local-reuse/install") => {
                    let body = serde_json::json!({
                        "repo": "github.com/gizlet/local-reuse",
                        "repository_id": 9002,
                        "id": bypass_id,
                        "name": "Bypass App",
                        "kind": "app",
                        "version": "1.0.0",
                        "tag": "v1.0.0",
                        "package": {
                            "file": "bypass.gzl",
                            "target": apps::device_target(),
                            "tier": "lite",
                            "size": bypass_gzl.len(),
                            "sha256": sha256_hex(&bypass_gzl),
                            "url": "/dl/bypass.gzl",
                            "assets": [{
                                "name": "gamedata", "kind": "dir", "mount": "game", "download": true, "required": true,
                                "file": "bypass.gzla", "size": bypass_gzla.len(), "sha256": sha256_hex(&bypass_gzla),
                                "url": "/dl/bypass.gzla",
                                "detect": [{ "files": ["local.dat"] }]
                            }]
                        }
                    })
                    .to_string()
                    .into_bytes();
                    MockResp { status: 200, etag: None, body }
                }
                ("POST", "/api/v1/updates") => {
                    let payload: serde_json::Value = serde_json::from_str(&req.body).unwrap();
                    assert_eq!(payload["split"], serde_json::json!(2), "updates must send split: 2");
                    let body = serde_json::json!({
                        "gizlets": [{
                            "repo": "github.com/gizlet/rpg-dlc",
                            "repository_id": 9001,
                            "id": id,
                            "installed": "1.0.0",
                            "status": "update",
                            "version": "1.1.0",
                            "tag": "v1.1.0",
                            "kind": "app",
                            "channel": "stable",
                            "package": {
                                "file": "rpg-1.1.0.gzl",
                                "target": apps::device_target(),
                                "tier": "lite",
                                "size": gzl_v2.len(),
                                "sha256": sha256_hex(&gzl_v2),
                                "url": "/dl/rpg-1.1.0.gzl",
                                "assets": [
                                    { "name": "base", "mount": "data", "download": true, "required": true, "file": "base.gzla", "size": base_v1.len(), "sha256": sha256_hex(&base_v1), "url": "/dl/base.gzla" },
                                    { "name": "zh-voice", "mount": "voice/zh", "download": true, "required": false, "file": "voice.gzla", "size": voice_v2.len(), "sha256": sha256_hex(&voice_v2), "url": "/dl/voice-v2.gzla" },
                                    { "name": "hd-tex", "mount": "hd", "download": true, "required": false, "file": "hd.gzla", "size": hd_v1.len(), "sha256": sha256_hex(&hd_v1), "url": "/dl/hd-v1.gzla" },
                                    { "name": "custom-mod", "kind": "dir", "mount": "mods", "download": false, "required": false }
                                ]
                            }
                        }]
                    })
                    .to_string()
                    .into_bytes();
                    MockResp { status: 200, etag: None, body }
                }
                ("GET", "/dl/rpg-1.0.0.gzl") => MockResp { status: 200, etag: None, body: gzl_v1.clone() },
                ("GET", "/dl/rpg-1.1.0.gzl") => MockResp { status: 200, etag: None, body: gzl_v2.clone() },
                ("GET", "/dl/base.gzla") => {
                    base_hits.fetch_add(1, Ordering::SeqCst);
                    MockResp { status: 200, etag: None, body: base_v1.clone() }
                }
                ("GET", "/dl/voice-v1.gzla") => {
                    voice_hits.fetch_add(1, Ordering::SeqCst);
                    MockResp { status: 200, etag: None, body: voice_v1.clone() }
                }
                ("GET", "/dl/voice-v2.gzla") => {
                    voice_hits.fetch_add(1, Ordering::SeqCst);
                    MockResp { status: 200, etag: None, body: voice_v2.clone() }
                }
                ("GET", "/dl/hd-v1.gzla") => {
                    hd_hits.fetch_add(1, Ordering::SeqCst);
                    MockResp { status: 200, etag: None, body: hd_v1.clone() }
                }
                ("GET", "/dl/bypass.gzl") => MockResp { status: 200, etag: None, body: bypass_gzl.clone() },
                ("GET", "/dl/bypass.gzla") => {
                    bypass_gzla_hits.fetch_add(1, Ordering::SeqCst);
                    MockResp { status: 200, etag: None, body: bypass_gzla.clone() }
                }
                _ => MockResp { status: 404, etag: None, body: Vec::new() },
            }
        })
    };

    // Use Store pointing at our mock mirror.
    std::env::set_var("GIZLET_MIRROR", &server_url);
    std::env::set_var("GIZLET_TIER", "lite");
    let lib = Library::new(prefix.clone());
    let store = Store::new(&lib);

    // A) Seed a local schema 2 external `asset-rules.json` entry (no `/api/v1/asset-rules.json` fetch)
    //    and verify `load_rules` / `sync_local_rules` preserve it offline.
    assert!(local_assets::load_rules(&prefix).entries.is_empty());
    let rules_path = local_assets::rules_path(&prefix);
    fs::create_dir_all(rules_path.parent().unwrap()).unwrap();
    fs::write(
        &rules_path,
        serde_json::json!({
            "schema": 2,
            "updated_at": "2026-12-19T00:00:00Z",
            "entries": [{
                "source": "external",
                "repo": "github.com/gizlet/local-reuse",
                "id": bypass_id,
                "name": "Bypass App",
                "asset": "gamedata",
                "kind": "dir",
                "mount": "game",
                "required": true,
                "download": true,
                "detect": [{ "files": ["local.dat"] }]
            }]
        })
        .to_string(),
    )
    .unwrap();
    let rules1 = local_assets::sync_local_rules(&lib).unwrap();
    assert_eq!(rules1.schema, RULES_SCHEMA_VERSION);
    assert_eq!(rules1.entries.len(), 1);
    assert_eq!(rules1.entries[0].source, AssetRuleSource::External);

    // B) Fresh Store install v1.0.0: downloads ONLY `.gzl` + required `base.gzla`!
    let app_v1 = store.install(&lib, "github.com/gizlet/rpg-dlc", Some(Channel::Stable), &mut |_| {}).unwrap();
    assert_eq!(base_hits.load(Ordering::SeqCst), 1);
    assert_eq!(voice_hits.load(Ordering::SeqCst), 0, "optional DLC must NOT auto-download on fresh install");
    assert_eq!(hd_hits.load(Ordering::SeqCst), 0);
    assert_eq!(fs::read(app_v1.dir.join("data/world.pak")).unwrap(), b"WORLD-V1");
    assert!(!app_v1.dir.join("voice/zh/v.ogg").exists());
    // Write a profile save to prove DLC ops preserve saves.
    fs::create_dir_all(lib.saves(id)).unwrap();
    fs::write(lib.saves(id).join("save.dat"), b"HERO").unwrap();

    // C) Single-DLC install (`zh-voice`)
    store.install_asset(&lib, id, "zh-voice", &mut |_| {}).unwrap();
    assert_eq!(voice_hits.load(Ordering::SeqCst), 1);
    assert_eq!(fs::read(app_v1.dir.join("voice/zh/v.ogg")).unwrap(), b"VOICE-V1");
    assert!(lib.is_hosted_asset_installed(&lib.get(id).unwrap(), "zh-voice"));

    // D) Hot update v1.0.0 -> v1.1.0: reuses unchanged `base` (0 B), updates installed `zh-voice`,
    //    and NEVER downloads unchecked `hd-tex`!
    phase.store(2, Ordering::SeqCst);
    let updates = store.updates(&lib).unwrap();
    let u = updates.iter().find(|u| u.id == id && u.has_update()).expect("update 1.1.0");
    let app_v2 = store.upgrade(&lib, u, &mut |_| {}).unwrap();
    assert_eq!(app_v2.manifest.version, "1.1.0");
    assert_eq!(base_hits.load(Ordering::SeqCst), 1, "unchanged base pack must be reused with 0 B download");
    assert_eq!(voice_hits.load(Ordering::SeqCst), 2, "installed optional DLC must update");
    assert_eq!(hd_hits.load(Ordering::SeqCst), 0, "unchecked optional DLC must NOT download during hot update");
    assert_eq!(fs::read(app_v2.dir.join("voice/zh/v.ogg")).unwrap(), b"VOICE-V2");

    // E) Single-DLC uninstall (`zh-voice`): removes files + empty dirs via `.CHECKSUMS`, keeps base & saves;
    //    refuses removing required `base`.
    assert!(store.remove_asset(&lib, id, "base").is_err(), "required slot cannot be removed");
    store.remove_asset(&lib, id, "zh-voice").unwrap();
    assert!(!app_v2.dir.join("voice").exists());
    assert!(!lib.is_hosted_asset_installed(&lib.get(id).unwrap(), "zh-voice"));
    assert_eq!(fs::read(app_v2.dir.join("data/world.pak")).unwrap(), b"WORLD-V1");
    assert_eq!(fs::read(lib.saves(id).join("save.dat")).unwrap(), b"HERO");

    // F) Outdated game GC error: server moves to v2.0.0 with new `hd-tex` sha256,
    //    while local installed game is still v1.1.0 -> `Error::UpdateGameRequired`!
    phase.store(3, Ordering::SeqCst);
    let err = store.install_asset(&lib, id, "hd-tex", &mut |_| {}).unwrap_err();
    assert!(
        matches!(err, store::Error::UpdateGameRequired { ref asset, .. } if asset == "hd-tex"),
        "expected UpdateGameRequired, got {err:?}"
    );

    // G) 0 B Local Bypass: scan a local dir matching `bypass_id`'s rule first,
    //    then Store-install `bypass_id` -> 0 requests to `/dl/bypass.gzla`!
    let local_root = tmp.0.join("local_disk");
    let local_game = local_root.join("my_bypass_game");
    fs::create_dir_all(&local_game).unwrap();
    fs::write(local_game.join("local.dat"), b"LOCAL-DATA").unwrap();
    let mounted = MountedVolumes::default(); // path-based key, exists on disk
    local_assets::scan_roots(&lib, &rules1, std::slice::from_ref(&local_root), &mounted).unwrap();
    let installed_bypass = store
        .install(&lib, "github.com/gizlet/local-reuse", Some(Channel::Stable), &mut |_| {})
        .unwrap();
    assert_eq!(bypass_gzla_hits.load(Ordering::SeqCst), 0, "required hosted slot with local cache hit must transfer 0 B");
    assert!(installed_bypass.dir.join("manifest.json").is_file());
    let bypass_slots = local_assets::resolve_app_slots(&lib, &installed_bypass, &mounted);
    assert!(matches!(bypass_slots[0].status, SlotStatus::Bound { mode: BindingMode::Auto, .. }));
    let rules_after_install = local_assets::load_rules(&prefix);
    assert!(
        rules_after_install.entries.iter().any(|e| {
            e.id == bypass_id
                && e.source == AssetRuleSource::Installed
                && e.repo == "github.com/gizlet/local-reuse"
        }),
        "Store install must record installed entry with repo in asset-rules.json: {rules_after_install:?}"
    );
    assert!(
        rules_after_install
            .entries
            .iter()
            .any(|e| e.id == bypass_id && e.source == AssetRuleSource::External),
        "Store install must preserve existing external entry for same app: {rules_after_install:?}"
    );
    assert!(
        !seen_paths.lock().unwrap().iter().any(|p| p.contains("asset-rules")),
        "Store must never request /api/v1/asset-rules.json"
    );

    std::env::remove_var("GIZLET_MIRROR");
    std::env::remove_var("GIZLET_TIER");
}

// ── Test 8: `runtime-pm` handoff env, `GIZLET_ASSETS_JSON`, & `MountPlan` ──

#[test]
fn launch_env_runtime_pm_handoff_and_mount_plan() {
    let tmp = TempDir::new("launch-env");
    let prefix = tmp.0.join("prefix");
    let lib = Library::new(prefix.clone());
    let tf2 = tmp.0.join("tf2");
    let gamedata_dir = tf2.join("ports/gtasa_zh");
    fs::create_dir_all(&gamedata_dir).unwrap();
    fs::write(gamedata_dir.join("main.scm"), b"GTA").unwrap();

    // `.zip` single-ROM file to verify resolved cache path in `GIZLET_LOCAL_ASSETS_JSON` & `MountPlan`!
    let rom_bytes = build_gba_rom(b"CASTLEVANIA2", b"A2CE", 2048);
    let rom_zip = tf2.join("aria.zip");
    fs::write(&rom_zip, make_raw_zip(&[(b"aria.gba", &rom_bytes, 0x800, 8, 0o100644, None)])).unwrap();

    // 1) `runtime-pm` app with local dir (`mount == ""`) + hosted DLC pack (`zh-audio`)
    let pm_id = "io.gizlet.pm-gtasa";
    let voice_gzla = make_gzla(pm_id, "zh-audio", "audio", &[("a.ogg", b"OGG")]);
    let pm_gzl = make_schema5_gzl(serde_json::json!({
        "schema": 5, "kind": "app", "id": pm_id, "name": "GTA SA PM",
        "version": "1.0.0", "runtime": 1, "target": apps::device_target(), "tier": "lite",
        "runner": "github.com/gizlet/runtime-pm",
        "entry": "gtasa.sh",
        "assets": [
            { "name": "gamedata", "kind": "dir", "mount": "", "download": false, "required": true },
            { "name": "zh-audio", "kind": "dir", "mount": "audio", "download": true, "required": true, "size": voice_gzla.len(), "sha256": sha256_hex(&voice_gzla) }
        ]
    }));
    let pm_gzl_path = tmp.0.join("pm.gzl");
    let pm_gzla_path = tmp.0.join(apps::asset_file(pm_id, "zh-audio"));
    fs::write(&pm_gzl_path, &pm_gzl).unwrap();
    fs::write(&pm_gzla_path, &voice_gzla).unwrap();
    let pm_app = lib
        .install_with_assets(
            &pm_gzl_path,
            &[apps::AssetInput {
                name: "zh-audio".into(),
                mount: "audio".into(),
                size: voice_gzla.len() as u64,
                sha256: sha256_hex(&voice_gzla),
                source: apps::AssetSource::File(pm_gzla_path),
            }],
        )
        .unwrap();
    assert!(local_assets::is_runtime_pm(&pm_app, None));

    let mounted = MountedVolumes::from_volumes(vec![VolumeInfo {
        key: "uuid:TF2-PM".into(),
        label: "TF2".into(),
        mount_root: fs::canonicalize(&tf2).unwrap(),
    }]);
    local_assets::manual_bind(&lib, pm_id, "gamedata", &gamedata_dir, &mounted).unwrap();

    let prep_pm = local_assets::prepare_launch(&lib, &pm_app, &mounted, true).unwrap();
    assert!(prep_pm.mount_plan.is_none(), "runtime-pm must NOT use launcher bind mounts");
    let env_map: BTreeMap<String, String> = prep_pm.envs.into_iter().collect();
    assert_eq!(env_map["GIZLET_ASSET_GAMEDATA_PATH"], fs::canonicalize(&gamedata_dir).unwrap().to_string_lossy());
    assert_eq!(env_map["GIZLET_ASSET_ZH_AUDIO_PATH"], pm_app.dir.join("audio").to_string_lossy());

    // Exact `runtime-pm` PR #9 JSON wire contract:
    let pm_local: serde_json::Value = serde_json::from_str(&env_map[local_assets::ENV_LOCAL_ASSETS_JSON]).unwrap();
    let arr = pm_local.as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["name"], "gamedata");
    assert_eq!(arr[0]["kind"], "dir");
    assert_eq!(arr[0]["mount"], "");
    assert_eq!(arr[0]["mode"], "manual");
    assert_eq!(arr[0]["path"], fs::canonicalize(&gamedata_dir).unwrap().to_string_lossy().as_ref());

    // `GIZLET_ASSETS_JSON` contains BOTH hosted + local slots:
    let all_assets: serde_json::Value = serde_json::from_str(&env_map[local_assets::ENV_ASSETS_JSON]).unwrap();
    assert_eq!(all_assets.as_array().unwrap().len(), 2);

    // 2) Non-`runtime-pm` app with `.zip` ROM slot (`mount = "rom.gba"`) + root dir (`mount = ""` -> OverlayFS)
    let native_id = "io.gizlet.native-rom";
    let native_gzl = make_schema5_gzl(serde_json::json!({
        "schema": 5, "kind": "app", "id": native_id, "name": "Native ROM",
        "version": "1.0.0", "runtime": 1, "target": apps::device_target(), "tier": "lite",
        "entry": "bin/run",
        "assets": [
            { "name": "rom-slot", "kind": "file", "mount": "rom.gba", "download": false, "required": true }
        ]
    }));
    let native_gzl_path = tmp.0.join("native.gzl");
    fs::write(&native_gzl_path, &native_gzl).unwrap();
    let native_app = lib.install(&native_gzl_path).unwrap();
    assert!(!local_assets::is_runtime_pm(&native_app, None));
    local_assets::manual_bind(&lib, native_id, "rom-slot", &rom_zip, &mounted).unwrap();

    let prep_native = local_assets::prepare_launch(&lib, &native_app, &mounted, false).unwrap();
    let native_envs: BTreeMap<String, String> = prep_native.envs.into_iter().collect();
    assert!(!native_envs.contains_key(local_assets::ENV_LOCAL_ASSETS_JSON), "non-runtime-pm must not emit GIZLET_LOCAL_ASSETS_JSON");
    assert!(native_envs.contains_key("GIZLET_ASSET_ROM_SLOT_PATH"));
    let plan = prep_native.mount_plan.expect("non-runtime-pm must produce MountPlan");
    assert_eq!(plan.binds.len(), 1);
    assert_eq!(plan.binds[0].kind, AssetKind::File);
    assert_eq!(plan.binds[0].target, native_app.dir.join("rom.gba"));
    assert!(plan.binds[0].source.starts_with(lib.rom_cache_dir(native_id)), "zip ROM must resolve to rom-cache file");
    assert_eq!(fs::read(&plan.binds[0].source).unwrap(), rom_bytes);
}

// ── Test 9 [P0]: Root-owned ROM cache & symlink-redirection rejection ────────

#[cfg(unix)]
#[test]
fn rom_cache_lives_under_root_owned_ancestors_and_rejects_symlink_redirection() {
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new("rom-cache-p0");
    let prefix = tmp.0.join("data");
    let lib = Library::new(prefix.clone());
    let app_id = "io.gizlet.rom-p0";

    // Cache MUST reside under `device/rom-cache/<id>` and NEVER under app-owned `device/cache/apps/<id>`.
    let rom_cache_dir = lib.rom_cache_dir(app_id);
    assert!(
        rom_cache_dir.starts_with(lib.device_dir().join("rom-cache")),
        "rom_cache_dir must live under device/rom-cache, got {}",
        rom_cache_dir.display()
    );
    assert!(
        !rom_cache_dir.starts_with(lib.cache_dir(app_id)),
        "rom_cache_dir must NOT be beneath app-owned XDG_CACHE_HOME"
    );

    let rom_bytes = b"ROM-P0-PAYLOAD-DATA";
    let rom_zip = tmp.0.join("game.zip");
    fs::write(&rom_zip, make_raw_zip(&[(b"game.gba", rom_bytes, 0x800, 8, 0o100644, None)])).unwrap();

    // 1) Symlink at `device/rom-cache` -> attacker directory must be rejected with zero writes.
    let attacker = tmp.0.join("attacker");
    fs::create_dir_all(&attacker).unwrap();
    fs::create_dir_all(lib.device_dir()).unwrap();
    symlink(&attacker, lib.rom_cache_root()).unwrap();
    let err = local_assets::ensure_zip_rom_cached(&lib, app_id, "rom", &rom_zip, "game.gba", None)
        .expect_err("symlink at device/rom-cache must be rejected");
    assert!(!err.is_empty());
    assert!(
        fs::read_dir(&attacker).unwrap().next().is_none(),
        "attacker dir must remain untouched when rom-cache root is a symlink"
    );
    fs::remove_file(lib.rom_cache_root()).unwrap();

    // 2) Symlink at `device/rom-cache/<app_id>` -> attacker directory must be rejected.
    fs::create_dir_all(lib.rom_cache_root()).unwrap();
    symlink(&attacker, &rom_cache_dir).unwrap();
    let err = local_assets::ensure_zip_rom_cached(&lib, app_id, "rom", &rom_zip, "game.gba", None)
        .expect_err("symlink at device/rom-cache/<id> must be rejected");
    assert!(!err.is_empty());
    assert!(
        fs::read_dir(&attacker).unwrap().next().is_none(),
        "attacker dir must remain untouched when per-app cache dir is a symlink"
    );
    fs::remove_file(&rom_cache_dir).unwrap();

    // 3) Symlink pre-placed at the exact destination filename pointing to a victim file must fail.
    let victim = tmp.0.join("victim.txt");
    fs::write(&victim, b"DO-NOT-OVERWRITE").unwrap();
    fs::create_dir_all(&rom_cache_dir).unwrap();
    let (expected_dest, _) =
        local_assets::rom_cache_entry_path(&lib, app_id, "rom", &rom_zip, "game.gba", None).unwrap();
    symlink(&victim, &expected_dest).unwrap();
    let err = local_assets::ensure_zip_rom_cached(&lib, app_id, "rom", &rom_zip, "game.gba", None)
        .expect_err("symlink at cached ROM destination must be rejected");
    assert!(err.contains("non-regular"), "unexpected error: {err}");
    assert_eq!(fs::read(&victim).unwrap(), b"DO-NOT-OVERWRITE");
    fs::remove_file(&expected_dest).unwrap();

    // 4) Direct `extract_zip_entry_to_file` into a symlinked parent directory must fail too.
    let sym_parent = tmp.0.join("sym-parent");
    symlink(&attacker, &sym_parent).unwrap();
    let mut zf = fs::File::open(&rom_zip).unwrap();
    let entry = local_assets::zip_inspect::read_central_directory(&mut zf).unwrap().pop().unwrap();
    assert!(
        local_assets::zip_inspect::extract_zip_entry_to_file(&rom_zip, &entry, &sym_parent.join("out.gba")).is_err(),
        "extract_zip_entry_to_file must reject symlink parent directory"
    );
    assert!(fs::read_dir(&attacker).unwrap().next().is_none());

    // 5) Legitimate extraction succeeds cleanly into `device/rom-cache/<app_id>/`.
    let cached = local_assets::ensure_zip_rom_cached(&lib, app_id, "rom", &rom_zip, "game.gba", None).unwrap();
    assert_eq!(cached, expected_dest);
    assert_eq!(fs::read(&cached).unwrap(), rom_bytes);
}

// ── Test 10 [P2]: Concurrent scan & manual/import binding serialization ──────

#[test]
fn concurrent_scan_and_manual_bind_never_lose_protected_bindings() {
    use std::sync::{Arc, Barrier};

    let tmp = TempDir::new("concurrent-bindings");
    let prefix = tmp.0.join("data");
    let lib = Library::new(prefix.clone());
    let app_id = "io.gizlet.conc-bind";

    let gzl = make_schema5_gzl(serde_json::json!({
        "schema": 5, "kind": "app", "id": app_id, "name": "Concurrent Bind",
        "version": "1.0.0", "runtime": 1, "target": apps::device_target(), "tier": "lite",
        "entry": "bin/run",
        "assets": [
            { "name": "slot-a", "kind": "dir", "mount": "a", "download": false, "required": true, "detect": [{ "files": ["a-unique.dat"] }] },
            { "name": "slot-b", "kind": "dir", "mount": "b", "download": false, "required": false, "detect": [{ "files": ["b-unique.dat"] }] },
            { "name": "slot-c", "kind": "dir", "mount": "c", "download": false, "required": false }
        ]
    }));
    let gzl_path = tmp.0.join("conc.gzl");
    fs::write(&gzl_path, &gzl).unwrap();
    lib.install(&gzl_path).unwrap();

    let tf2 = tmp.0.join("tf2");
    let auto_a = tf2.join("auto-a");
    let auto_b = tf2.join("auto-b");
    let manual_a = tf2.join("manual-a");
    fs::create_dir_all(&auto_a).unwrap();
    fs::create_dir_all(&auto_b).unwrap();
    fs::create_dir_all(&manual_a).unwrap();
    fs::write(auto_a.join("a-unique.dat"), b"auto-a").unwrap();
    fs::write(auto_b.join("b-unique.dat"), b"auto-b").unwrap();
    fs::write(manual_a.join("custom.dat"), b"manual-a").unwrap();

    let import_zip = tmp.0.join("slot-c.zip");
    fs::write(&import_zip, make_raw_zip(&[(b"pack.bin", b"unpacked-c", 0x800, 8, 0o100644, None)])).unwrap();

    let mounted = MountedVolumes::from_volumes(vec![VolumeInfo {
        key: "uuid:CONC-1".into(),
        label: "TF2".into(),
        mount_root: fs::canonicalize(&tf2).unwrap(),
    }]);

    // Part A: Deterministic lock contention — hold `asset-bindings.lock` via `update_bindings`
    // while another thread runs `scan_roots`. Write a `Manual` binding for `slot-a` before
    // releasing the lock; `scan_roots` MUST wait for the lock, reload the saved manual binding,
    // preserve `slot-a`, and bind `slot-b` as `Auto`.
    let barrier = Arc::new(Barrier::new(2));
    let b_scan = Arc::clone(&barrier);
    let prefix_scan = prefix.clone();
    let tf2_scan = tf2.clone();
    let mounted_scan = mounted.clone();
    let scan_thread = std::thread::spawn(move || {
        let lib_s = Library::new(prefix_scan);
        b_scan.wait();
        local_assets::scan_roots(&lib_s, &AssetRulesFile::default(), std::slice::from_ref(&tf2_scan), &mounted_scan)
            .unwrap()
    });

    let canon_manual_a = fs::canonicalize(&manual_a).unwrap();
    local_assets::update_bindings(&prefix, |bindings| {
        barrier.wait();
        // Give `scan_roots` time to finish disk traversal and block on `asset-bindings.lock`.
        std::thread::sleep(std::time::Duration::from_millis(40));
        bindings
            .apps
            .entry(app_id.to_string())
            .or_default()
            .insert(
                "slot-a".into(),
                local_assets::SlotBinding {
                    mode: BindingMode::Manual,
                    kind: AssetKind::Dir,
                    volume: Some("uuid:CONC-1".into()),
                    volume_root: Some(fs::canonicalize(&tf2).unwrap().to_string_lossy().into_owned()),
                    path: canon_manual_a.to_string_lossy().into_owned(),
                    zip_entry: None,
                    zip_entry_b64: None,
                },
            );
        Ok((true, ()))
    })
    .unwrap();

    let summary = scan_thread.join().unwrap();
    assert!(summary.protected_bindings_preserved >= 1);

    let after = local_assets::load_bindings(&prefix);
    assert_eq!(after.apps[app_id]["slot-a"].mode, BindingMode::Manual);
    assert_eq!(after.apps[app_id]["slot-a"].path, canon_manual_a.to_string_lossy());
    assert_eq!(after.apps[app_id]["slot-b"].mode, BindingMode::Auto);

    // Part B: Concurrent overlap stress — repeated parallel `scan_roots`, `manual_bind`,
    // `import_archive`, and `bind_installed_app_from_cache` must never drop protected bindings.
    let manifest = lib.get(app_id).unwrap().manifest;
    let start = Arc::new(Barrier::new(4));
    let mut handles = Vec::new();
    {
        let p = prefix.clone();
        let t = tf2.clone();
        let m = mounted.clone();
        let s = Arc::clone(&start);
        handles.push(std::thread::spawn(move || {
            let l = Library::new(p);
            s.wait();
            for _ in 0..8 {
                local_assets::scan_roots(&l, &AssetRulesFile::default(), std::slice::from_ref(&t), &m).unwrap();
            }
        }));
    }
    {
        let p = prefix.clone();
        let ma = manual_a.clone();
        let m = mounted.clone();
        let s = Arc::clone(&start);
        handles.push(std::thread::spawn(move || {
            let l = Library::new(p);
            s.wait();
            for _ in 0..8 {
                local_assets::manual_bind(&l, app_id, "slot-a", &ma, &m).unwrap();
            }
        }));
    }
    {
        let p = prefix.clone();
        let z = import_zip.clone();
        let s = Arc::clone(&start);
        handles.push(std::thread::spawn(move || {
            let l = Library::new(p);
            s.wait();
            for _ in 0..4 {
                local_assets::import_archive(&l, app_id, "slot-c", &z).unwrap();
            }
        }));
    }
    {
        let p = prefix.clone();
        let mf = manifest.clone();
        let m = mounted.clone();
        let s = Arc::clone(&start);
        handles.push(std::thread::spawn(move || {
            s.wait();
            for _ in 0..8 {
                local_assets::bind_installed_app_from_cache(&p, &mf, &m).unwrap();
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }

    let final_b = local_assets::load_bindings(&prefix);
    assert_eq!(final_b.apps[app_id]["slot-a"].mode, BindingMode::Manual);
    assert_eq!(final_b.apps[app_id]["slot-b"].mode, BindingMode::Auto);
    assert_eq!(final_b.apps[app_id]["slot-c"].mode, BindingMode::Unpacked);
}

// ── Test 11 [P1/P2]: File+download rejection & LocalBypass runner entries ────

#[cfg(not(feature = "gizlet-os"))]
#[test]
fn local_bypass_allows_runner_entry_inside_hosted_asset_slot() {
    let tmp = TempDir::new("local-bypass-runner-entry");
    let prefix = tmp.0.join("data");
    let lib = Library::new(prefix.clone());

    // 1) [P1] `kind = "file"` with `download = true` MUST be rejected (hosted `.gzla` packs are dir archives).
    let bad_file_id = "io.gizlet.bad-hosted-file";
    let dummy_gzla = make_gzla(bad_file_id, "rom", "", &[("rom.gba", b"GBA-ROM-DATA")]);
    let bad_manifest = serde_json::json!({
        "schema": 5, "kind": "app", "id": bad_file_id, "name": "Bad Hosted File",
        "version": "1.0.0", "runtime": 1, "target": apps::device_target(), "tier": "lite",
        "runner": "github.com/gizlet/runtime-retroarch",
        "entry": "roms/game.gba",
        "assets": [
            {
                "name": "rom",
                "kind": "file",
                "mount": "roms/game.gba",
                "download": true,
                "required": true,
                "size": dummy_gzla.len(),
                "sha256": sha256_hex(&dummy_gzla)
            }
        ]
    });
    let err = apps::Manifest::parse(&bad_manifest.to_string())
        .expect_err("kind = \"file\" with download = true must be rejected");
    assert!(err.contains("download = false"), "unexpected error: {err}");
    let bad_gzl_path = tmp.0.join("bad-hosted-file.gzl");
    fs::write(&bad_gzl_path, make_schema5_gzl(bad_manifest)).unwrap();
    assert!(
        lib.install_with_assets(&bad_gzl_path, &[]).is_err(),
        "installing a kind=file download=true package must fail"
    );

    // 2) Runner app whose `entry` lives inside a `download = true, required = true, kind = "dir"`
    //    slot (`mount = "gamedata"` and `mount = ""`).
    let dir_id = "io.gizlet.bypass-dir";
    let dir_gzla = make_gzla(dir_id, "gamedata", "gamedata", &[("game.exe", b"EXE-DATA")]);
    let dir_manifest = serde_json::json!({
        "schema": 5, "kind": "app", "id": dir_id, "name": "Bypass Dir",
        "version": "1.0.0", "runtime": 1, "target": apps::device_target(), "tier": "lite",
        "runner": "github.com/gizlet/runtime-pm",
        "entry": "gamedata/game.exe",
        "assets": [
            {
                "name": "gamedata",
                "kind": "dir",
                "mount": "gamedata",
                "download": true,
                "required": true,
                "size": dir_gzla.len(),
                "sha256": sha256_hex(&dir_gzla),
                "detect": [{ "files": ["game.exe"] }]
            }
        ]
    });
    let dir_gzl_path = tmp.0.join("bypass-dir.gzl");
    fs::write(&dir_gzl_path, make_schema5_gzl(dir_manifest)).unwrap();

    // Missing required hosted slot MUST still fail.
    assert!(
        lib.install_with_assets(&dir_gzl_path, &[]).is_err(),
        "omitting a required hosted slot must fail"
    );

    // Satisfying via `AssetSource::LocalBypass` MUST succeed even though staging has no `gamedata/game.exe`.
    let installed_dir = lib
        .install_with_assets(
            &dir_gzl_path,
            &[apps::AssetInput {
                name: "gamedata".into(),
                mount: "gamedata".into(),
                size: dir_gzla.len() as u64,
                sha256: sha256_hex(&dir_gzla),
                source: apps::AssetSource::LocalBypass,
            }],
        )
        .expect("LocalBypass dir slot must satisfy deferred runner entry");
    assert_eq!(installed_dir.id(), dir_id);
    assert!(!installed_dir.dir.join("gamedata/game.exe").exists());

    // 3) End-to-end through `Store::install`: pre-installed runner + pre-indexed local dir
    //    triggers 0 B `LocalBypass` download and installs cleanly without `has no entry file`.
    let runner_id = "io.gizlet.runtime-retroarch";
    let runner_dir = lib.runtimes_dir().join(runner_id);
    fs::create_dir_all(runner_dir.join("bin")).unwrap();
    fs::write(runner_dir.join("bin/run"), b"#!/bin/sh\n").unwrap();
    fs::write(runner_dir.join("runner.sqfs"), b"sqsh").unwrap();
    fs::write(
        runner_dir.join("manifest.json"),
        serde_json::json!({
            "schema": 3, "kind": "runtime", "id": runner_id, "name": "RetroArch",
            "version": "1.0.0", "runtime": 1, "target": apps::device_target(), "tier": "lite",
            "entry": "bin/run", "rootfs": "runner.sqfs"
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        lib.runtime_origin_path(runner_id),
        serde_json::json!({
            "repo": "github.com/gizlet/runtime-retroarch",
            "version": "1.0.0",
            "tag": "v1.0.0",
            "sha256": "0".repeat(64)
        })
        .to_string(),
    )
    .unwrap();

    let store_app_id = "io.gizlet.store-bypass-dir";
    let local_root = tmp.0.join("local-tf2");
    let local_pack_dir = local_root.join("my-romset");
    fs::create_dir_all(&local_pack_dir).unwrap();
    fs::write(local_pack_dir.join("unique-bypass-entry.gba"), b"STORE-BYPASS-ROM").unwrap();

    let store_gzla = make_gzla(store_app_id, "romset", "roms", &[("unique-bypass-entry.gba", b"STORE-BYPASS-ROM")]);
    let store_manifest = serde_json::json!({
        "schema": 5, "kind": "app", "id": store_app_id, "name": "Store Bypass Dir",
        "version": "1.0.0", "runtime": 1, "target": apps::device_target(), "tier": "lite",
        "runner": "github.com/gizlet/runtime-retroarch",
        "entry": "roms/unique-bypass-entry.gba",
        "assets": [
            {
                "name": "romset",
                "kind": "dir",
                "mount": "roms",
                "download": true,
                "required": true,
                "size": store_gzla.len(),
                "sha256": sha256_hex(&store_gzla),
                "detect": [{ "files": ["unique-bypass-entry.gba"] }]
            }
        ]
    });
    let store_gzl = make_schema5_gzl(store_manifest);

    // Pre-populate `asset-index.json` via manual scan (no auto-scan during Store install!).
    let rules = AssetRulesFile {
        schema: RULES_SCHEMA_VERSION,
        updated_at: "2026-12-17T00:00:00Z".into(),
        entries: vec![AssetRuleEntry {
            source: AssetRuleSource::External,
            repo: "github.com/gizlet/store-bypass-dir".into(),
            id: store_app_id.into(),
            name: "Store Bypass Dir".into(),
            names: BTreeMap::new(),
            asset: "romset".into(),
            kind: AssetKind::Dir,
            mount: "roms".into(),
            required: true,
            download: true,
            detect: vec![DetectRule {
                files: vec!["unique-bypass-entry.gba".into()],
                ..DetectRule::default()
            }],
        }],
    };
    let host_mounted = MountedVolumes::detect();
    local_assets::scan_roots(&lib, &rules, std::slice::from_ref(&local_root), &host_mounted).unwrap();

    let gzla_hits = Arc::new(AtomicUsize::new(0));
    let server_url = {
        let gzla_hits = Arc::clone(&gzla_hits);
        let store_gzl = store_gzl.clone();
        let store_gzla = store_gzla.clone();
        spawn_mock_server(move |req| {
            let path_only = req.path.split('?').next().unwrap_or(&req.path);
            match (req.method.as_str(), path_only) {
                ("GET", "/api/v1/gizlets/github.com/gizlet/store-bypass-dir/install") => {
                    let body = serde_json::json!({
                        "repo": "github.com/gizlet/store-bypass-dir",
                        "repository_id": 9100,
                        "id": store_app_id,
                        "name": "Store Bypass Dir",
                        "kind": "app",
                        "version": "1.0.0",
                        "tag": "v1.0.0",
                        "package": {
                            "file": "store-bypass.gzl",
                            "target": apps::device_target(),
                            "tier": "lite",
                            "size": store_gzl.len(),
                            "sha256": sha256_hex(&store_gzl),
                            "url": "/dl/store-bypass.gzl",
                            "assets": [{
                                "name": "romset", "kind": "dir", "mount": "roms",
                                "download": true, "required": true,
                                "file": "romset.gzla", "size": store_gzla.len(), "sha256": sha256_hex(&store_gzla),
                                "url": "/dl/romset.gzla",
                                "detect": [{ "files": ["unique-bypass-entry.gba"] }]
                            }]
                        },
                        "runtimes": [{
                            "id": runner_id, "repo": "github.com/gizlet/runtime-retroarch",
                            "version": "1.0.0", "file": "runner.gzl", "url": "/dl/runner.gzl",
                            "size": 100, "sha256": "0".repeat(64)
                        }]
                    })
                    .to_string()
                    .into_bytes();
                    MockResp { status: 200, etag: None, body }
                }
                ("GET", "/dl/store-bypass.gzl") => MockResp { status: 200, etag: None, body: store_gzl.clone() },
                ("GET", "/dl/romset.gzla") => {
                    gzla_hits.fetch_add(1, Ordering::SeqCst);
                    MockResp { status: 200, etag: None, body: store_gzla.clone() }
                }
                _ => MockResp { status: 404, etag: None, body: Vec::new() },
            }
        })
    };

    std::env::set_var("GIZLET_MIRROR", &server_url);
    std::env::set_var("GIZLET_TIER", "lite");
    let store = Store::new(&lib);
    store
        .install(&lib, "github.com/gizlet/store-bypass-dir", Some(Channel::Stable), &mut |_| {})
        .expect("Store::install must succeed with LocalBypass for runner entry inside hosted slot");
    assert_eq!(
        gzla_hits.load(Ordering::SeqCst),
        0,
        "hosted .gzla must NOT be downloaded when LocalBypass satisfies it"
    );
    let bindings = local_assets::load_bindings(&prefix);
    assert_eq!(bindings.apps[store_app_id]["romset"].mode, BindingMode::Auto);
}

// ── Test 12 [P1]: Offline TF2 binding falls back to installed Hosted pack ────

#[test]
fn offline_local_binding_falls_back_to_installed_hosted_pack() {
    let tmp = TempDir::new("offline-hosted-fallback");
    let prefix = tmp.0.join("data");
    let lib = Library::new(prefix.clone());
    let app_id = "io.gizlet.hosted-fallback";

    let gzla = make_gzla(app_id, "gamedata", "game", &[("world.pak", b"HOSTED-COPY")]);
    let gzl = make_schema5_gzl(serde_json::json!({
        "schema": 5, "kind": "app", "id": app_id, "name": "Hosted Fallback",
        "version": "1.0.0", "runtime": 1, "target": apps::device_target(), "tier": "lite",
        "entry": "bin/run",
        "assets": [{
            "name": "gamedata", "kind": "dir", "mount": "game",
            "download": true, "required": true,
            "size": gzla.len(), "sha256": sha256_hex(&gzla),
            "detect": [{ "files": ["world.pak"] }]
        }]
    }));
    let gzl_path = tmp.0.join("app.gzl");
    let gzla_path = tmp.0.join(apps::asset_file(app_id, "gamedata"));
    fs::write(&gzl_path, &gzl).unwrap();
    fs::write(&gzla_path, &gzla).unwrap();

    let pkg = lib
        .install_with_assets(
            &gzl_path,
            &[apps::AssetInput {
                name: "gamedata".into(),
                mount: "game".into(),
                size: gzla.len() as u64,
                sha256: sha256_hex(&gzla),
                source: apps::AssetSource::File(gzla_path),
            }],
        )
        .unwrap();
    assert!(lib.is_hosted_asset_installed(&pkg, "gamedata"));

    // Scan TF2 containing a matching copy -> creates an `Auto` binding on `uuid:TF2-FB`.
    let tf2 = tmp.0.join("tf2");
    let tf2_game = tf2.join("game-copy");
    fs::create_dir_all(&tf2_game).unwrap();
    fs::write(tf2_game.join("world.pak"), b"TF2-COPY").unwrap();
    let mounted_tf2 = MountedVolumes::from_volumes(vec![VolumeInfo {
        key: "uuid:TF2-FB".into(),
        label: "TF2".into(),
        mount_root: fs::canonicalize(&tf2).unwrap(),
    }]);
    local_assets::scan_roots(&lib, &AssetRulesFile::default(), std::slice::from_ref(&tf2), &mounted_tf2).unwrap();
    let bindings = local_assets::load_bindings(&prefix);
    assert_eq!(bindings.apps[app_id]["gamedata"].mode, BindingMode::Auto);

    // Unplug TF2 -> MUST fall back to the installed `Hosted` copy instead of reporting `Offline`!
    let unplugged = MountedVolumes::from_volumes(vec![]);
    let slots = local_assets::resolve_app_slots(&lib, &pkg, &unplugged);
    assert_eq!(slots.len(), 1);
    assert_eq!(
        slots[0].status,
        SlotStatus::Hosted { path: pkg.dir.join("game").to_string_lossy().into_owned() },
        "unplugged TF2 must fall back to installed Hosted pack"
    );
    local_assets::check_launch_readiness(&lib, &pkg, &unplugged)
        .expect("app with installed hosted pack must remain launchable when TF2 is removed");
    let prep = local_assets::prepare_launch(&lib, &pkg, &unplugged, false).unwrap();
    assert!(prep.mount_plan.is_none(), "fallback to Hosted needs no local bind mount");
}

// ── Test 13 [P2]: Shared-UUID bind mounts in `/proc/self/mountinfo` ──────────

#[test]
fn shared_uuid_bind_mounts_preserve_mount_root_and_never_cross_relocate() {
    // Synthetic R36S `/proc/self/mountinfo`: `/data`, `/run/gizlet/profile`, and `/home` all
    // share the same ext4 partition `/dev/mmcblk0p3` (UUID `DATA-EXT4-1111`), while TF2 is a
    // separate exFAT partition `/dev/mmcblk1p1` (UUID `TF2-CARD-2222`).
    let mountinfo = "\
29 1 179:3 / /data rw,relatime shared:10 - ext4 /dev/mmcblk0p3 rw\n\
30 25 179:3 /profiles/p1 /run/gizlet/profile rw,relatime shared:10 - ext4 /dev/mmcblk0p3 rw\n\
31 1 179:3 /profiles/p1/home /home rw,relatime shared:10 - ext4 /dev/mmcblk0p3 rw\n\
32 1 179:65 / /media/tf2 rw,relatime - exfat /dev/mmcblk1p1 rw\n";

    let volumes = local_assets::parse_linux_mountinfo(
        mountinfo,
        |src| match src {
            "/dev/mmcblk0p3" => Some("DATA-EXT4-1111".into()),
            "/dev/mmcblk1p1" => Some("TF2-CARD-2222".into()),
            _ => None,
        },
        |src| match src {
            "/dev/mmcblk0p3" => Some("DATA".into()),
            "/dev/mmcblk1p1" => Some("TF2".into()),
            _ => None,
        },
    );
    assert_eq!(volumes.len(), 4);
    assert_eq!(volumes[0].key, "uuid:DATA-EXT4-1111");
    assert_eq!(volumes[0].mount_root, PathBuf::from("/data"));
    assert_eq!(volumes[1].key, "uuid:DATA-EXT4-1111:/profiles/p1");
    assert_eq!(volumes[1].mount_root, PathBuf::from("/run/gizlet/profile"));
    assert_eq!(volumes[2].key, "uuid:DATA-EXT4-1111:/profiles/p1/home");
    assert_eq!(volumes[2].mount_root, PathBuf::from("/home"));
    assert_eq!(volumes[3].key, "uuid:TF2-CARD-2222");
    assert_eq!(volumes[3].mount_root, PathBuf::from("/media/tf2"));

    let mounted = MountedVolumes::from_volumes(volumes);

    // Selecting volume for `/home/roms/game.gba` picks the `/home` bind-mount entry, NOT `/data`.
    let home_vol = mounted.volume_for_path(Path::new("/home/roms/game.gba"));
    assert_eq!(home_vol.key, "uuid:DATA-EXT4-1111:/profiles/p1/home");
    assert_eq!(home_vol.mount_root, PathBuf::from("/home"));

    // Resolving `/home/roms/game.gba` keeps `/home/roms/game.gba` — NEVER relocates to `/data/roms/game.gba`!
    assert_eq!(
        mounted.resolve_bound_path(
            Some(&home_vol.key),
            Some("/home"),
            "/home/roms/game.gba",
        ),
        Some(PathBuf::from("/home/roms/game.gba"))
    );

    // Even a legacy binding recorded with bare `uuid:DATA-EXT4-1111` + `volume_root = "/home"`
    // preserves `/home/roms/game.gba` instead of cross-relocating onto `/data/roms/game.gba`!
    assert_eq!(
        mounted.resolve_bound_path(
            Some("uuid:DATA-EXT4-1111"),
            Some("/home"),
            "/home/roms/game.gba",
        ),
        Some(PathBuf::from("/home/roms/game.gba"))
    );

    // Unmounting `/home` while `/data` stays mounted marks the `/home` bind mount offline
    // instead of falsely relocating `/home/roms/game.gba` to `/data/roms/game.gba`.
    let home_unmounted = MountedVolumes::from_volumes(
        mounted
            .volumes
            .iter()
            .filter(|v| v.mount_root != Path::new("/home"))
            .cloned()
            .collect(),
    );
    assert!(!home_unmounted.is_volume_mounted(&home_vol.key));
    assert_eq!(
        home_unmounted.resolve_bound_path(Some(&home_vol.key), Some("/home"), "/home/roms/game.gba"),
        None
    );

    // Removable TF2 card (`fs_root == "/"`) still relocates cleanly when mounted at a new path.
    let tf2_moved = MountedVolumes::from_volumes(vec![VolumeInfo {
        key: "uuid:TF2-CARD-2222".into(),
        label: "TF2".into(),
        mount_root: PathBuf::from("/media/tf2-slot2"),
    }]);
    assert_eq!(
        tf2_moved.resolve_bound_path(
            Some("uuid:TF2-CARD-2222"),
            Some("/media/tf2"),
            "/media/tf2/roms/game.gba",
        ),
        Some(PathBuf::from("/media/tf2-slot2/roms/game.gba"))
    );
}

// ── Test 14 [P1]: umask 077 safe mount targets, overlay views, and caches ────

#[cfg(unix)]
#[test]
fn umask_077_keeps_mount_targets_overlay_view_and_caches_traversable() {
    use std::os::unix::fs::PermissionsExt;

    struct UmaskGuard(libc::mode_t);
    impl Drop for UmaskGuard {
        fn drop(&mut self) {
            unsafe {
                libc::umask(self.0);
            }
        }
    }

    let tmp = TempDir::new("umask-077");
    let prefix = tmp.0.join("data");
    let lib = Library::new(prefix.clone());
    let app_id = "io.gizlet.umask-test";

    let gzl = make_schema5_gzl(serde_json::json!({
        "schema": 5, "kind": "app", "id": app_id, "name": "Umask Test",
        "version": "1.0.0", "runtime": 1, "target": apps::device_target(), "tier": "lite",
        "entry": "bin/run",
        "assets": [
            { "name": "rom", "kind": "file", "mount": "rom/sub/game.gba", "download": false, "required": true },
            { "name": "pack", "kind": "dir", "mount": "data/sub/pack", "download": false, "required": false }
        ]
    }));
    let gzl_path = tmp.0.join("umask.gzl");
    fs::write(&gzl_path, &gzl).unwrap();
    let pkg = lib.install(&gzl_path).unwrap();

    let rom_zip = tmp.0.join("game.zip");
    fs::write(&rom_zip, make_raw_zip(&[(b"game.gba", b"UMASK-ROM", 0x800, 8, 0o100644, None)])).unwrap();
    let import_zip = tmp.0.join("pack.zip");
    fs::write(&import_zip, make_raw_zip(&[(b"nested/file.dat", b"PACK-DATA", 0x800, 8, 0o100644, None)])).unwrap();

    let mode = |p: &Path| fs::symlink_metadata(p).unwrap().permissions().mode() & 0o777;

    let _guard = UmaskGuard(unsafe { libc::umask(0o077) });

    // 1) File bind mount target + newly created ancestors under `<pkg_dir>`: dirs 0755, file 0644.
    let file_target = pkg.dir.join("rom/sub/game.gba");
    local_assets::ensure_bind_target(&file_target, AssetKind::File).unwrap();
    assert_eq!(mode(&pkg.dir.join("rom")), 0o755);
    assert_eq!(mode(&pkg.dir.join("rom/sub")), 0o755);
    assert_eq!(mode(&file_target), 0o644);

    // 2) Dir bind mount target + newly created ancestors under `<pkg_dir>`: all dirs 0755.
    let dir_target = pkg.dir.join("data/sub/pack");
    local_assets::ensure_bind_target(&dir_target, AssetKind::Dir).unwrap();
    assert_eq!(mode(&pkg.dir.join("data")), 0o755);
    assert_eq!(mode(&pkg.dir.join("data/sub")), 0o755);
    assert_eq!(mode(&dir_target), 0o755);

    // 3) Overlay view root + app view dir (mirrors `/run/gizlet-app-view/<id>`): all dirs 0755.
    let view_dir = tmp.0.join("run/gizlet-app-view").join(app_id);
    local_assets::prepare_overlay_view_dir(&view_dir).unwrap();
    assert_eq!(mode(&tmp.0.join("run")), 0o755);
    assert_eq!(mode(&tmp.0.join("run/gizlet-app-view")), 0o755);
    assert_eq!(mode(&view_dir), 0o755);

    // 4) `.zip` ROM cache under `device/rom-cache/<id>/`: root 0711, app dir 0755, ROM file 0644.
    let cached_rom = local_assets::ensure_zip_rom_cached(&lib, app_id, "rom", &rom_zip, "game.gba", None).unwrap();
    assert_eq!(mode(&lib.rom_cache_root()), 0o711);
    assert_eq!(mode(&lib.rom_cache_dir(app_id)), 0o755);
    assert_eq!(mode(&cached_rom), 0o644);

    // 5) Imported archive under `device/user-assets/<id>/<slot>/`: roots 0711, unpacked dirs 0755, files 0644.
    let (binding, _, _) = local_assets::import_archive(&lib, app_id, "pack", &import_zip).unwrap();
    let unpacked = PathBuf::from(&binding.path);
    assert_eq!(mode(&lib.user_assets_dir()), 0o711);
    assert_eq!(mode(unpacked.parent().unwrap()), 0o711);
    assert_eq!(mode(&unpacked), 0o755);
    assert_eq!(mode(&unpacked.join("nested")), 0o755);
    assert_eq!(mode(&unpacked.join("nested/file.dat")), 0o644);
}

// ── Test 15 [P2]: Crash-recoverable optional DLC publication ─────────────────

#[test]
fn interrupted_optional_dlc_publication_is_recovered_cleanly() {
    let tmp = TempDir::new("dlc-crash-recovery");
    let prefix = tmp.0.join("data");
    let lib = Library::new(prefix.clone());
    let app_id = "io.gizlet.dlc-recover";

    let base_gzla = make_gzla(app_id, "base", "data", &[("world.pak", b"BASE-WORLD")]);
    let voice_gzla = make_gzla(
        app_id,
        "zh-voice",
        "voice/zh",
        &[("clip1.ogg", b"VOICE-1"), ("sub/clip2.ogg", b"VOICE-2")],
    );
    let gzl = make_schema5_gzl(serde_json::json!({
        "schema": 5, "kind": "app", "id": app_id, "name": "DLC Recover",
        "version": "1.0.0", "runtime": 1, "target": apps::device_target(), "tier": "lite",
        "entry": "bin/run",
        "assets": [
            {
                "name": "base", "kind": "dir", "mount": "data",
                "download": true, "required": true,
                "size": base_gzla.len(), "sha256": sha256_hex(&base_gzla)
            },
            {
                "name": "zh-voice", "kind": "dir", "mount": "voice/zh",
                "download": true, "required": false,
                "size": voice_gzla.len(), "sha256": sha256_hex(&voice_gzla)
            }
        ]
    }));
    let gzl_path = tmp.0.join("app.gzl");
    let base_path = tmp.0.join(apps::asset_file(app_id, "base"));
    let voice_path = tmp.0.join(apps::asset_file(app_id, "zh-voice"));
    fs::write(&gzl_path, &gzl).unwrap();
    fs::write(&base_path, &base_gzla).unwrap();
    fs::write(&voice_path, &voice_gzla).unwrap();

    let pkg = lib
        .install_with_assets(
            &gzl_path,
            &[apps::AssetInput {
                name: "base".into(),
                mount: "data".into(),
                size: base_gzla.len() as u64,
                sha256: sha256_hex(&base_gzla),
                source: apps::AssetSource::File(base_path),
            }],
        )
        .unwrap();
    fs::create_dir_all(lib.saves(app_id)).unwrap();
    fs::write(lib.saves(app_id).join("save.dat"), b"MY-SAVE").unwrap();

    // 1) Simulate power loss mid-move during fresh optional DLC install:
    //    `.pending` journal + partial files in `<pkg_dir>` + leftover `.install-asset-*` stage.
    let meta_dir = pkg.dir.join(".gizlet/assets");
    fs::create_dir_all(pkg.dir.join("voice/zh/sub")).unwrap();
    fs::write(pkg.dir.join("voice/zh/clip1.ogg"), b"VOICE-1").unwrap();
    let pending_sums = format!(
        "{}  clip1.ogg\n{}  sub/clip2.ogg\n",
        sha256_hex(b"VOICE-1"),
        sha256_hex(b"VOICE-2")
    );
    fs::write(meta_dir.join("zh-voice.CHECKSUMS.pending"), &pending_sums).unwrap();
    fs::write(meta_dir.join("zh-voice.DIRS.pending"), "sub\n").unwrap();
    let leftover_stage = lib.apps_dir().join(format!(".install-asset-{app_id}-zh-voice-99999"));
    fs::create_dir_all(&leftover_stage).unwrap();
    fs::write(leftover_stage.join("leftover"), b"x").unwrap();

    // Trigger recovery (via `lib.get(app_id)` / `lib.scan()`): orphans & pending markers vanish!
    let recovered = lib.get(app_id).unwrap();
    assert!(!lib.is_hosted_asset_installed(&recovered, "zh-voice"));
    assert!(!pkg.dir.join("voice/zh/clip1.ogg").exists(), "partially moved DLC file must be cleaned up");
    assert!(!pkg.dir.join("voice/zh/sub").exists(), "empty pending subdir must be pruned");
    assert!(!pkg.dir.join("voice").exists(), "empty mount ancestor must be pruned");
    assert!(!meta_dir.join("zh-voice.CHECKSUMS.pending").exists());
    assert!(!meta_dir.join("zh-voice.DIRS.pending").exists());
    assert!(!leftover_stage.exists());
    // Base package, required asset, and saves are 100% untouched.
    assert!(pkg.dir.join("bin/run").is_file());
    assert_eq!(fs::read(pkg.dir.join("data/world.pak")).unwrap(), b"BASE-WORLD");
    assert_eq!(fs::read(lib.saves(app_id).join("save.dat")).unwrap(), b"MY-SAVE");

    // 2) Clean install afterwards commits atomically with zero `.pending` files remaining.
    lib.install_asset_pack(app_id, "zh-voice", &voice_path).unwrap();
    assert!(lib.is_hosted_asset_installed(&recovered, "zh-voice"));
    assert!(!meta_dir.join("zh-voice.CHECKSUMS.pending").exists());
    assert!(!meta_dir.join("zh-voice.DIRS.pending").exists());
    assert_eq!(fs::read(pkg.dir.join("voice/zh/sub/clip2.ogg")).unwrap(), b"VOICE-2");

    // 3) Simulate power loss mid-replacement of an already-installed optional DLC:
    //    both committed `.CHECKSUMS` and `.CHECKSUMS.pending` exist -> cleanly rolls back optional DLC.
    fs::write(pkg.dir.join("voice/zh/new_extra.ogg"), b"PARTIAL-V2").unwrap();
    let v2_pending_sums = format!(
        "{}  clip1.ogg\n{}  new_extra.ogg\n",
        sha256_hex(b"VOICE-1"),
        sha256_hex(b"PARTIAL-V2")
    );
    fs::write(meta_dir.join("zh-voice.CHECKSUMS.pending"), &v2_pending_sums).unwrap();
    fs::write(meta_dir.join("zh-voice.DIRS.pending"), "").unwrap();

    let after_replace_crash = lib.get(app_id).unwrap();
    assert!(!lib.is_hosted_asset_installed(&after_replace_crash, "zh-voice"));
    assert!(!pkg.dir.join("voice/zh/new_extra.ogg").exists());
    assert!(!pkg.dir.join("voice/zh/clip1.ogg").exists());
    assert!(!pkg.dir.join("voice/zh/sub/clip2.ogg").exists());
    assert!(!pkg.dir.join("voice").exists());
    assert!(pkg.dir.join("bin/run").is_file());
    assert_eq!(fs::read(pkg.dir.join("data/world.pak")).unwrap(), b"BASE-WORLD");
    assert_eq!(fs::read(lib.saves(app_id).join("save.dat")).unwrap(), b"MY-SAVE");
}

// ── Test 16 [P2]: ZIP extraction CRC32 verification (stored & deflated) ──────

#[test]
fn zip_extraction_rejects_corrupted_crc32_for_stored_and_deflated_entries() {
    let tmp = TempDir::new("zip-crc32");
    let prefix = tmp.0.join("data");
    let lib = Library::new(prefix.clone());
    let app_id = "io.gizlet.crc-test";

    let gzl = make_schema5_gzl(serde_json::json!({
        "schema": 5, "kind": "app", "id": app_id, "name": "CRC Test",
        "version": "1.0.0", "runtime": 1, "target": apps::device_target(), "tier": "lite",
        "entry": "bin/run",
        "assets": [
            { "name": "rom", "kind": "file", "mount": "rom.gba", "download": false, "required": true },
            { "name": "pack", "kind": "dir", "mount": "pack", "download": false, "required": false }
        ]
    }));
    let gzl_path = tmp.0.join("crc.gzl");
    fs::write(&gzl_path, &gzl).unwrap();
    lib.install(&gzl_path).unwrap();

    // 1) Stored (`method = 0`) ZIP with a single flipped payload byte (length unchanged, CRC32 invalid).
    let payload = b"STORED-GBA-ROM-CONTENT-1234567890";
    let mut stored_zip = make_raw_zip(&[(b"game.gba", payload, 0x800, 0, 0o100644, None)]);
    let pos = stored_zip
        .windows(payload.len())
        .position(|w| w == payload)
        .expect("payload bytes present in stored zip");
    stored_zip[pos + 3] ^= 0xFF;
    let stored_path = tmp.0.join("corrupt-stored.zip");
    fs::write(&stored_path, &stored_zip).unwrap();

    let err_rom = local_assets::ensure_zip_rom_cached(&lib, app_id, "rom", &stored_path, "game.gba", None)
        .expect_err("corrupted stored ROM entry must fail CRC32 verification");
    assert!(err_rom.contains("CRC32 mismatch"), "unexpected error: {err_rom}");
    assert!(
        fs::read_dir(lib.rom_cache_dir(app_id)).map_or(true, |mut rd| rd.next().is_none()),
        "corrupted ROM extraction must leave zero files in rom-cache"
    );

    let err_imp = local_assets::import_archive(&lib, app_id, "pack", &stored_path)
        .expect_err("corrupted stored archive import must fail CRC32 verification");
    assert!(err_imp.contains("CRC32 mismatch"), "unexpected error: {err_imp}");
    assert!(!lib.user_asset_dir(app_id, "pack").exists(), "corrupted import must leave zero published dirs");

    // 2) Deflated (`method = 8`) ZIP whose decompressed bytes are valid & exact length but fail
    //    central-directory CRC32 verification (corrupting a bit in a stored-block deflate stream
    //    or CD CRC32 so raw-deflate inflation succeeds cleanly while CRC32 catches the corruption).
    let deflate_payload = b"DEFLATED-GBA-ROM-PAYLOAD-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    let mut deflated_zip = make_raw_zip(&[(b"game.gba", deflate_payload, 0x800, 8, 0o100644, None)]);
    // Flip a bit in the central directory header's CRC32 field (offset +16 from PK\x01\x02).
    let cd_sig = deflated_zip
        .windows(4)
        .position(|w| w == [0x50, 0x4b, 0x01, 0x02])
        .expect("central directory header present");
    deflated_zip[cd_sig + 16] ^= 0x01;
    let deflated_path = tmp.0.join("corrupt-deflate.zip");
    fs::write(&deflated_path, &deflated_zip).unwrap();

    let err_def_rom =
        local_assets::ensure_zip_rom_cached(&lib, app_id, "rom", &deflated_path, "game.gba", None)
            .expect_err("corrupted deflated ROM entry must fail CRC32 verification");
    assert!(err_def_rom.contains("CRC32 mismatch"), "unexpected error: {err_def_rom}");
    assert!(
        fs::read_dir(lib.rom_cache_dir(app_id)).map_or(true, |mut rd| rd.next().is_none()),
        "corrupted deflated ROM extraction must leave zero files in rom-cache"
    );

    let err_def_imp = local_assets::import_archive(&lib, app_id, "pack", &deflated_path)
        .expect_err("corrupted deflated archive import must fail CRC32 verification");
    assert!(err_def_imp.contains("CRC32 mismatch"), "unexpected error: {err_def_imp}");
    assert!(!lib.user_asset_dir(app_id, "pack").exists());
}

#[test]
fn mountinfo_skips_squashfs_and_blkid_export_parses_uuid_and_label() {
    let mountinfo = "\
18 1 7:0 / /usr/lib/gizlet/runtime-1 ro,relatime - squashfs /dev/loop0 ro\n\
19 1 7:1 / /run/gizlet/runtimes/pm ro,relatime - erofs /dev/loop1 ro\n\
29 1 179:3 / /data rw,relatime - ext4 /dev/mmcblk0p3 rw\n\
32 1 179:65 / /media/tf2 rw,relatime - exfat /dev/mmcblk1p1 rw\n";

    let mut probed_sources = Vec::new();
    let volumes = local_assets::parse_linux_mountinfo(
        mountinfo,
        |src| {
            probed_sources.push(src.to_string());
            match src {
                "/dev/mmcblk0p3" => Some("DATA-UUID".into()),
                "/dev/mmcblk1p1" => Some("TF2-UUID".into()),
                _ => None,
            }
        },
        |_| None,
    );
    assert_eq!(volumes.len(), 2, "squashfs and erofs loop mounts must be ignored");
    assert_eq!(probed_sources, vec!["/dev/mmcblk0p3", "/dev/mmcblk1p1"]);

    let (uuid, label) = local_assets::parse_blkid_export(
        "DEVNAME=/dev/mmcblk1p1\nLABEL=EASYROMS\nUUID=ABCD-1234\nTYPE=exfat\n",
    );
    assert_eq!(uuid.as_deref(), Some("ABCD-1234"));
    assert_eq!(label.as_deref(), Some("EASYROMS"));

    let (empty_uuid, empty_label) = local_assets::parse_blkid_export("DEVNAME=/dev/mmcblk0p3\nTYPE=ext4\n");
    assert_eq!(empty_uuid, None);
    assert_eq!(empty_label, None);

    let noop = local_assets::PreparedLaunch::noop(Path::new("/data/apps/demo"));
    assert!(noop.envs.is_empty());
    assert!(noop.mount_plan.is_none());
    assert_eq!(noop.effective_app_dir, PathBuf::from("/data/apps/demo"));
}

#[test]
fn bucket_size_filter_skips_mismatched_zip_and_original_outranks_hack_variants() {
    let tmp = TempDir::new("rank-and-size-gate");
    let prefix = tmp.0.join("data");
    let tf2 = tmp.0.join("tf2");
    fs::create_dir_all(tf2.join("Roms/SFC/04-冒险解谜")).unwrap();
    fs::create_dir_all(tf2.join("Roms/SFC/11-修改版")).unwrap();
    fs::create_dir_all(tf2.join("Roms/GBA")).unwrap();
    fs::create_dir_all(tf2.join("Roms/FC/11-FC改版游戏")).unwrap();

    let lib = Library::new(prefix.clone());

    // 1) SNES Super Metroid: clean localized ROM vs `11-修改版/` cheat ROM.
    let mut sm_rom = vec![0u8; 3_145_728];
    sm_rom[32_704..32_725].copy_from_slice(b"Super Metroid        ");
    fs::write(
        tf2.join("Roms/SFC/11-修改版/超级银河战士[导弹不减+不减血].zip"),
        make_raw_zip(&[(b"sm-hack.sfc", &sm_rom, 0x800, 8, 0o100644, None)]),
    )
    .unwrap();
    fs::write(
        tf2.join("Roms/SFC/04-冒险解谜/超级银河战士[简].zip"),
        make_raw_zip(&[(b"sm-clean.sfc", &sm_rom, 0x800, 8, 0o100644, None)]),
    )
    .unwrap();

    // 2) GBA Aria of Sorrow: clean ROM vs Maria hack.
    let mut aos_rom = vec![0u8; 262_144];
    aos_rom[160..172].copy_from_slice(b"CASTLEVANIA2");
    aos_rom[172..176].copy_from_slice(b"A2CJ");
    fs::write(
        tf2.join("Roms/GBA/恶魔城3 玛利亚之章.zip"),
        make_raw_zip(&[(b"aosMariaRenard.gba", &aos_rom, 0x800, 8, 0o100644, None)]),
    )
    .unwrap();
    fs::write(
        tf2.join("Roms/GBA/恶魔城3 晓月圆舞曲.zip"),
        make_raw_zip(&[(b"aos.gba", &aos_rom, 0x800, 8, 0o100644, None)]),
    )
    .unwrap();

    // 3) Size-gated NES SHA-256 rule: sole match in `11-FC改版游戏/` still binds,
    //    and a wrong-sized `.nes` inside a zip with corrupted deflate payload is skipped in O(1)
    //    without even attempting decompression.
    let nes_rom = vec![0x4Eu8; 40_976];
    let nes_sha = sha256_hex(&nes_rom);
    fs::write(tf2.join("Roms/FC/11-FC改版游戏/超级玛丽.nes"), &nes_rom).unwrap();
    let other_nes = vec![0x55u8; 16_384];
    let mut mismatched_zip = make_raw_zip(&[(b"other.nes", &other_nes, 0x800, 8, 0o100644, None)]);
    // Flip a CRC bit in central directory; if size pre-filter didn't skip it, reading would still
    // never match, and importantly the size filter exits before decompression.
    if let Some(pos) = mismatched_zip.windows(4).position(|w| w == [0x50, 0x4b, 0x01, 0x02]) {
        mismatched_zip[pos + 16] ^= 0x55;
    }
    fs::write(tf2.join("Roms/FC/unrelated.zip"), &mismatched_zip).unwrap();

    // Install the 3 Schema 5 shells.
    for (id, name, zh_name, mount, detect) in [
        (
            "io.gizlet.s.super-metroid",
            "Super Metroid",
            "超级银河战士",
            "rom/sm.sfc",
            serde_json::json!([{
                "extensions": [".sfc", ".smc"],
                "checks": [
                    { "offset": 32704, "equals": "Super Metroid        " },
                    { "min_bytes": 3145728, "max_bytes": 3145728 }
                ]
            }]),
        ),
        (
            "io.gizlet.s.castlevania-aria-of-sorrow",
            "Castlevania: Aria of Sorrow",
            "恶魔城：晓月圆舞曲",
            "rom/aos.gba",
            serde_json::json!([{
                "extensions": [".gba"],
                "checks": [
                    { "offset": 160, "equals": "CASTLEVANIA2" },
                    { "offset": 172, "equals": ["A2CE", "A2CJ"] }
                ]
            }]),
        ),
        (
            "io.gizlet.s.super-mario-bros",
            "Super Mario Bros.",
            "超级马里奥兄弟",
            "rom/smb.nes",
            serde_json::json!([{
                "extensions": [".nes"],
                "sha256": [nes_sha],
                "checks": [
                    { "min_bytes": 40976, "max_bytes": 40976 }
                ]
            }]),
        ),
    ] {
        let gzl = make_schema5_gzl(serde_json::json!({
            "schema": 5, "kind": "app", "id": id, "name": name,
            "names": { "zh-CN": zh_name },
            "version": "0.2.1", "runtime": 1, "target": apps::device_target(), "tier": "lite",
            "runner": "github.com/gizlet/runtime-rag",
            "entry": mount,
            "assets": [{
                "name": "rom", "kind": "file", "mount": mount,
                "download": false, "required": true, "detect": detect
            }]
        }));
        let p = tmp.0.join(format!("{id}.gzl"));
        fs::write(&p, &gzl).unwrap();
        lib.install(&p).unwrap();
    }

    let mounted = MountedVolumes::from_volumes(vec![VolumeInfo {
        key: "uuid:TB-CN-64G".into(),
        label: "TB_CN_64G".into(),
        mount_root: fs::canonicalize(&tf2).unwrap(),
    }]);

    let summary = local_assets::scan_roots(&lib, &AssetRulesFile::default(), &[tf2.clone()], &mounted).unwrap();
    assert_eq!(summary.volumes_updated, 1);
    assert_eq!(summary.matched_games, 3);
    // Name-first fast scan must skip `unrelated.zip` without even opening it!
    assert_eq!(summary.zips_inspected, 4, "only the 4 title-matched candidate ZIPs should be inspected, skipping unrelated.zip");
    let vol_idx = &local_assets::load_index(&prefix).volumes["uuid:TB-CN-64G"];
    assert_eq!(vol_idx.indexed_files, 6);
    assert_eq!(vol_idx.indexed_zips, 5);
    assert!(vol_idx.file_index_bytes > 0);
    assert!(local_assets::file_index::file_index_path(&prefix, "uuid:TB-CN-64G").is_file());

    let bindings = local_assets::load_bindings(&prefix);
    assert!(
        bindings.apps["io.gizlet.s.super-metroid"]["rom"].path.contains("04-冒险解谜/超级银河战士[简].zip"),
        "expected clean ROM over hack, got {:?}",
        bindings.apps["io.gizlet.s.super-metroid"]["rom"].path
    );
    assert!(
        bindings.apps["io.gizlet.s.castlevania-aria-of-sorrow"]["rom"].path.contains("恶魔城3 晓月圆舞曲.zip"),
        "expected clean Aria ROM over Maria hack, got {:?}",
        bindings.apps["io.gizlet.s.castlevania-aria-of-sorrow"]["rom"].path
    );
    assert!(
        bindings.apps["io.gizlet.s.super-mario-bros"]["rom"].path.contains("超级玛丽.nes"),
        "sole match in hack folder must still bind"
    );
}

#[test]
fn scan_cancel_remove_volume_index_and_app_playability_states() {
    use std::sync::atomic::AtomicBool;

    let tmp = TempDir::new("cancel-remove-playability");
    let prefix = tmp.0.join("data");
    let tf2 = tmp.0.join("tf2");
    fs::create_dir_all(tf2.join("Roms/GB")).unwrap();

    let mut rom = vec![0u8; 32_768];
    rom[308..314].copy_from_slice(b"TETRIS");
    let rom_path = tf2.join("Roms/GB/Tetris.gb");
    fs::write(&rom_path, &rom).unwrap();

    let lib = Library::new(prefix.clone());
    let gzl = make_schema5_gzl(serde_json::json!({
        "schema": 5, "kind": "app", "id": "io.gizlet.s.tetris", "name": "Tetris",
        "version": "0.2.0", "runtime": 1, "target": apps::device_target(), "tier": "lite",
        "runner": "github.com/gizlet/runtime-rag",
        "entry": "rom/tetris.gb",
        "assets": [{
            "name": "rom", "kind": "file", "mount": "rom/tetris.gb",
            "title": "Game Boy ROM",
            "download": false, "required": true,
            "detect": [{ "extensions": [".gb"], "checks": [
                { "offset": 308, "equals": "TETRIS" },
                { "min_bytes": 32768, "max_bytes": 32768 }
            ]}]
        }]
    }));
    let gzl_path = tmp.0.join("tetris.gzl");
    fs::write(&gzl_path, &gzl).unwrap();
    let app = lib.install(&gzl_path).unwrap();

    let mounted = MountedVolumes::from_volumes(vec![VolumeInfo {
        key: "uuid:TF2-CARD".into(),
        label: "MY_TF2".into(),
        mount_root: fs::canonicalize(&tf2).unwrap(),
    }]);

    // 1) Before scan -> Missing.
    let p_missing = local_assets::app_playability_with(
        &lib,
        &app,
        &mounted,
        &local_assets::load_bindings(&prefix),
        &local_assets::load_index(&prefix),
        "en",
    );
    assert_eq!(
        p_missing,
        local_assets::AppPlayability::Missing { slot_title: "Game Boy ROM".into() }
    );

    // 2) Pre-cancelled scan returns Cancelled without writing index or bindings.
    let cancelled = AtomicBool::new(true);
    let err = local_assets::scan_roots_with_control(
        &lib,
        &AssetRulesFile::default(),
        &[tf2.clone()],
        &mounted,
        &cancelled,
        &mut |_| {},
    )
    .expect_err("cancelled scan must return Err(Cancelled)");
    assert_eq!(err, local_assets::ScanRunError::Cancelled);
    assert!(local_assets::load_index(&prefix).volumes.is_empty());

    // 3) Real scan reports progress, writes index, and makes app Ready.
    let not_cancelled = AtomicBool::new(false);
    let mut progress_events = 0usize;
    let summary = local_assets::scan_roots_with_control(
        &lib,
        &AssetRulesFile::default(),
        &[tf2.clone()],
        &mounted,
        &not_cancelled,
        &mut |_| progress_events += 1,
    )
    .unwrap();
    assert!(progress_events >= 1);
    assert_eq!(summary.matches_found, 1);

    let bindings = local_assets::load_bindings(&prefix);
    let index = local_assets::load_index(&prefix);
    assert_eq!(
        local_assets::app_playability_with(&lib, &app, &mounted, &bindings, &index, "en"),
        local_assets::AppPlayability::Ready
    );

    // 4) Unplugged volume -> Offline with volume label.
    let unplugged = MountedVolumes::default();
    assert_eq!(
        local_assets::app_playability_with(&lib, &app, &unplugged, &bindings, &index, "en"),
        local_assets::AppPlayability::Offline {
            slot_title: "Game Boy ROM".into(),
            volume_label: "MY_TF2".into(),
        }
    );

    // 5) remove_volume_index prunes auto binding and removes index without touching ROM file.
    let pruned = local_assets::remove_volume_index(&lib, "uuid:TF2-CARD", &mounted).unwrap();
    assert_eq!(pruned, 1);
    assert!(local_assets::load_index(&prefix).volumes.is_empty());
    assert!(rom_path.is_file(), "removing volume index must NEVER delete files on card");
}

#[test]
fn concurrent_scan_and_remove_volume_index_preserve_index_binding_consistency() {
    let tmp = TempDir::new("race-scan-remove");
    let prefix = tmp.0.join("data");
    let tf2 = tmp.0.join("tf2");
    fs::create_dir_all(tf2.join("Roms/GB")).unwrap();

    let mut rom = vec![0u8; 32_768];
    rom[308..314].copy_from_slice(b"TETRIS");
    fs::write(tf2.join("Roms/GB/Tetris.gb"), &rom).unwrap();

    let lib = Library::new(prefix.clone());
    let gzl = make_schema5_gzl(serde_json::json!({
        "schema": 5, "kind": "app", "id": "io.gizlet.s.tetris", "name": "Tetris",
        "version": "0.2.0", "runtime": 1, "target": apps::device_target(), "tier": "lite",
        "runner": "github.com/gizlet/runtime-rag",
        "entry": "rom/tetris.gb",
        "assets": [{
            "name": "rom", "kind": "file", "mount": "rom/tetris.gb",
            "download": false, "required": true,
            "detect": [{ "extensions": [".gb"], "checks": [
                { "offset": 308, "equals": "TETRIS" },
                { "min_bytes": 32768, "max_bytes": 32768 }
            ]}]
        }]
    }));
    let gzl_path = tmp.0.join("tetris.gzl");
    fs::write(&gzl_path, &gzl).unwrap();
    lib.install(&gzl_path).unwrap();

    let canonical_tf2 = fs::canonicalize(&tf2).unwrap();
    let prefix_scan = prefix.clone();
    let tf2_scan = tf2.clone();
    let mount_scan = canonical_tf2.clone();
    let t_scan = std::thread::spawn(move || {
        let lib = Library::new(prefix_scan);
        let mounted = MountedVolumes::from_volumes(vec![VolumeInfo {
            key: "uuid:TF2-RACE".into(),
            label: "RACE_TF2".into(),
            mount_root: mount_scan,
        }]);
        for _ in 0..20 {
            local_assets::scan_roots(&lib, &AssetRulesFile::default(), std::slice::from_ref(&tf2_scan), &mounted)
                .unwrap();
        }
    });

    let prefix_rm = prefix.clone();
    let mount_rm = canonical_tf2.clone();
    let t_rm = std::thread::spawn(move || {
        let lib = Library::new(prefix_rm);
        let mounted = MountedVolumes::from_volumes(vec![VolumeInfo {
            key: "uuid:TF2-RACE".into(),
            label: "RACE_TF2".into(),
            mount_root: mount_rm,
        }]);
        for _ in 0..20 {
            let _ = local_assets::remove_volume_index(&lib, "uuid:TF2-RACE", &mounted).unwrap();
        }
    });

    t_scan.join().unwrap();
    t_rm.join().unwrap();

    // Final invariant: `asset-index.json` and `asset-bindings.json` must agree on whether
    // `uuid:TF2-RACE` is present (never an orphan auto binding pointing to a removed volume).
    let index = local_assets::load_index(&prefix);
    let bindings = local_assets::load_bindings(&prefix);
    let vol_indexed = index.volumes.contains_key("uuid:TF2-RACE");
    let slot_bound = bindings
        .apps
        .get("io.gizlet.s.tetris")
        .and_then(|slots| slots.get("rom"))
        .is_some_and(|b| b.volume.as_deref() == Some("uuid:TF2-RACE"));
    assert_eq!(
        vol_indexed, slot_bound,
        "index presence ({vol_indexed}) and auto binding ({slot_bound}) diverged after concurrent scan/remove"
    );
    assert_eq!(
        vol_indexed,
        local_assets::file_index::file_index_path(&prefix, "uuid:TF2-RACE").is_file(),
        "persisted file-index .json.gz must stay synchronized with asset-index.json"
    );
}

#[test]
fn persisted_file_index_supports_zero_scan_install_rematch_and_deep_scan_fallback() {
    use std::sync::atomic::AtomicBool;

    let tmp = TempDir::new("file-index-rematch-deep");
    let prefix = tmp.0.join("data");
    let tf2 = tmp.0.join("tf2");
    fs::create_dir_all(tf2.join("Roms/GB")).unwrap();
    fs::create_dir_all(tf2.join("Roms/GBA")).unwrap();

    // 1) Named GB zip (matches fast filename-first scan) + unnamed numeric GBA zip (only Deep scan finds it) + 20 noise zips.
    let mut tetris = vec![0u8; 32_768];
    tetris[308..314].copy_from_slice(b"TETRIS");
    fs::write(
        tf2.join("Roms/GB/俄罗斯方块.zip"),
        make_raw_zip(&[(b"tetris.gb", &tetris, 0x800, 8, 0o100644, None)]),
    )
    .unwrap();

    let aria_rom = build_gba_rom(b"CASTLEVANIA2", b"A2CE", 4096);
    fs::write(
        tf2.join("Roms/GBA/0001.zip"),
        make_raw_zip(&[(b"0001.gba", &aria_rom, 0x800, 8, 0o100644, None)]),
    )
    .unwrap();

    for i in 0..20 {
        let noise = format!("noise-payload-{i}");
        fs::write(
            tf2.join(format!("Roms/GB/无关游戏_{i:02}.zip")),
            make_raw_zip(&[(b"other.gb", noise.as_bytes(), 0x800, 0, 0o100644, None)]),
        )
        .unwrap();
    }

    let lib = Library::new(prefix.clone());
    let mounted = MountedVolumes::from_volumes(vec![VolumeInfo {
        key: "uuid:CARD-IDX".into(),
        label: "MY_CARD".into(),
        mount_root: fs::canonicalize(&tf2).unwrap(),
    }]);

    // Initial fast scan with NO games installed yet: builds the full 22-file `.json.gz` file index!
    let cancel = AtomicBool::new(false);
    let initial = local_assets::scan_roots_with_options(
        &lib,
        &AssetRulesFile::default(),
        &[tf2.clone()],
        &mounted,
        local_assets::ScanMode::Fast,
        &cancel,
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(initial.files_visited, 22);
    assert_eq!(initial.zips_inspected, 0);
    assert!(local_assets::file_index::file_index_path(&prefix, "uuid:CARD-IDX").is_file());

    // Now install Tetris AFTER the initial scan: `bind_installed_app_from_cache` locates `俄罗斯方块.zip`
    // directly from the cached `.json.gz` file index without re-walking the card!
    let tetris_gzl = make_schema5_gzl(serde_json::json!({
        "schema": 5, "kind": "app", "id": "io.gizlet.s.tetris", "name": "Tetris",
        "names": { "zh-CN": "俄罗斯方块" },
        "version": "0.2.0", "runtime": 1, "target": apps::device_target(), "tier": "lite",
        "runner": "github.com/gizlet/runtime-rag",
        "entry": "rom/tetris.gb",
        "assets": [{
            "name": "rom", "kind": "file", "mount": "rom/tetris.gb",
            "download": false, "required": true,
            "detect": [{ "extensions": [".gb"], "checks": [
                { "offset": 308, "equals": "TETRIS" },
                { "min_bytes": 32768, "max_bytes": 32768 }
            ]}]
        }]
    }));
    let tetris_gzl_path = tmp.0.join("tetris.gzl");
    fs::write(&tetris_gzl_path, &tetris_gzl).unwrap();
    let tetris_app = lib.install(&tetris_gzl_path).unwrap();
    let bound = local_assets::bind_installed_app_from_cache(&prefix, &tetris_app.manifest, &mounted).unwrap();
    assert_eq!(bound, 1, "newly installed app must bind immediately via cached file index");
    let bindings = local_assets::load_bindings(&prefix);
    assert!(bindings.apps["io.gizlet.s.tetris"]["rom"].path.ends_with("俄罗斯方块.zip"));

    // Install Aria of Sorrow whose zip on card is unnamed (`0001.zip`):
    // - Rematch (Fast mode) inspects ONLY name-matched zips (1 zip: 俄罗斯方块.zip) and skips 20 noise zips + 0001.zip.
    // - Deep mode inspects all 22 zips and finds `0001.zip`!
    let aria_gzl = make_schema5_gzl(serde_json::json!({
        "schema": 5, "kind": "app", "id": "io.gizlet.s.castlevania-aria-of-sorrow",
        "name": "Castlevania: Aria of Sorrow",
        "names": { "zh-CN": "恶魔城：晓月圆舞曲" },
        "version": "0.2.0", "runtime": 1, "target": apps::device_target(), "tier": "lite",
        "runner": "github.com/gizlet/runtime-rag",
        "entry": "rom/aria.gba",
        "assets": [{
            "name": "rom", "kind": "file", "mount": "rom/aria.gba",
            "download": false, "required": true,
            "detect": [{ "extensions": [".gba"], "checks": [
                { "offset": 160, "equals": "CASTLEVANIA2" },
                { "offset": 172, "equals": "A2CE" }
            ]}]
        }]
    }));
    let aria_gzl_path = tmp.0.join("aria.gzl");
    fs::write(&aria_gzl_path, &aria_gzl).unwrap();
    lib.install(&aria_gzl_path).unwrap();

    let rematch = local_assets::scan_roots_with_options(
        &lib,
        &AssetRulesFile::default(),
        &[tf2.clone()],
        &mounted,
        local_assets::ScanMode::Rematch,
        &cancel,
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(rematch.scan_mode, local_assets::ScanMode::Rematch);
    assert_eq!(rematch.zips_inspected, 1, "fast rematch must skip all 20 noise zips and unnamed 0001.zip");
    assert_eq!(rematch.matched_games, 1);

    let deep = local_assets::scan_roots_with_options(
        &lib,
        &AssetRulesFile::default(),
        &[tf2.clone()],
        &mounted,
        local_assets::ScanMode::Deep,
        &cancel,
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(deep.scan_mode, local_assets::ScanMode::Deep);
    assert_eq!(deep.zips_inspected, 22);
    assert_eq!(deep.matched_games, 2, "deep scan must find unnamed 0001.zip as well");
    let bindings_after_deep = local_assets::load_bindings(&prefix);
    assert!(bindings_after_deep.apps["io.gizlet.s.castlevania-aria-of-sorrow"]["rom"]
        .path
        .ends_with("0001.zip"));

    // Subsequent Fast scan AND Rematch MUST preserve & revalidate `0001.zip` (never drop Deep-Scan discoveries!),
    // while still skipping all 20 unrelated noise zips!
    let fast_after_deep = local_assets::scan_roots_with_options(
        &lib,
        &AssetRulesFile::default(),
        &[tf2.clone()],
        &mounted,
        local_assets::ScanMode::Fast,
        &cancel,
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(
        fast_after_deep.zips_inspected, 2,
        "fast scan after deep scan should inspect ONLY the 1 name-matched zip + 1 previously known deep-scan zip"
    );
    assert_eq!(fast_after_deep.matched_games, 2);
    assert!(local_assets::load_bindings(&prefix).apps["io.gizlet.s.castlevania-aria-of-sorrow"]["rom"]
        .path
        .ends_with("0001.zip"));

    let rematch_after_deep = local_assets::scan_roots_with_options(
        &lib,
        &AssetRulesFile::default(),
        &[tf2.clone()],
        &mounted,
        local_assets::ScanMode::Rematch,
        &cancel,
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(rematch_after_deep.zips_inspected, 2);
    assert_eq!(rematch_after_deep.matched_games, 2);

    // Deleting `0001.zip` and running Fast scan MUST prune the stale binding cleanly.
    fs::remove_file(tf2.join("Roms/GBA/0001.zip")).unwrap();
    let fast_after_delete = local_assets::scan_roots_with_options(
        &lib,
        &AssetRulesFile::default(),
        &[tf2.clone()],
        &mounted,
        local_assets::ScanMode::Fast,
        &cancel,
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(fast_after_delete.matched_games, 1);
    assert!(
        !local_assets::load_bindings(&prefix)
            .apps
            .contains_key("io.gizlet.s.castlevania-aria-of-sorrow"),
        "deleted deep-scan zip must be pruned on next scan"
    );

    // Removing the volume index deletes BOTH `asset-index.json` entry and the `.json.gz` cache.
    local_assets::remove_volume_index(&lib, "uuid:CARD-IDX", &mounted).unwrap();
    assert!(!local_assets::file_index::file_index_path(&prefix, "uuid:CARD-IDX").is_file());
}

#[test]
fn explicit_subtree_scan_succeeds_when_containing_volume_is_mounted_at_root() {
    let tmp = TempDir::new("root-mounted-subtree");
    let prefix = tmp.0.join("data");
    let roms_dir = tmp.0.join("user-roms");
    fs::create_dir_all(&roms_dir).unwrap();

    let mut tetris = vec![0u8; 32_768];
    tetris[308..314].copy_from_slice(b"TETRIS");
    fs::write(
        roms_dir.join("Tetris.zip"),
        make_raw_zip(&[(b"tetris.gb", &tetris, 0x800, 8, 0o100644, None)]),
    )
    .unwrap();

    let lib = Library::new(prefix.clone());
    let gzl = make_schema5_gzl(serde_json::json!({
        "schema": 5, "kind": "app", "id": "io.gizlet.s.tetris", "name": "Tetris",
        "version": "0.2.0", "runtime": 1, "target": apps::device_target(), "tier": "lite",
        "runner": "github.com/gizlet/runtime-rag",
        "entry": "rom/tetris.gb",
        "assets": [{
            "name": "rom", "kind": "file", "mount": "rom/tetris.gb",
            "download": false, "required": true,
            "detect": [{ "extensions": [".gb"], "checks": [
                { "offset": 308, "equals": "TETRIS" },
                { "min_bytes": 32768, "max_bytes": 32768 }
            ]}]
        }]
    }));
    let gzl_path = tmp.0.join("tetris.gzl");
    fs::write(&gzl_path, &gzl).unwrap();
    lib.install(&gzl_path).unwrap();

    // Simulate a standard Linux rootfs where `/` owns the UUID volume containing `/tmp/.../user-roms`.
    let mounted = MountedVolumes::from_volumes(vec![VolumeInfo {
        key: "uuid:LINUX-ROOTFS".into(),
        label: "rootfs".into(),
        mount_root: PathBuf::from("/"),
    }]);

    let summary = local_assets::scan_roots(&lib, &AssetRulesFile::default(), &[roms_dir.clone()], &mounted)
        .expect("subtree scan under a root-mounted volume must succeed");
    assert_eq!(summary.volumes_updated, 1);
    assert_eq!(summary.matched_games, 1);
    let bindings = local_assets::load_bindings(&prefix);
    let binding = &bindings.apps["io.gizlet.s.tetris"]["rom"];
    assert!(binding.path.ends_with("Tetris.zip"));
    assert_eq!(
        mounted.resolve_bound_path(binding.volume.as_deref(), binding.volume_root.as_deref(), &binding.path),
        Some(PathBuf::from(&binding.path)),
        "a user-selected subtree stays available when its filesystem is mounted at /"
    );

    // Rematch against the persisted subtree file index must also succeed without rejecting `/`.
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let rematch = local_assets::scan_roots_with_options(
        &lib,
        &AssetRulesFile::default(),
        &[roms_dir],
        &mounted,
        local_assets::ScanMode::Rematch,
        &cancel,
        &mut |_| {},
    )
    .expect("rematch on a root-mounted subtree volume must succeed");
    assert_eq!(rematch.matched_games, 1);
}

#[test]
fn dir_name_rule_matches_directory_at_max_scan_depth_boundary() {
    let tmp = TempDir::new("max-depth-dir-rule");
    let prefix = tmp.0.join("data");
    let tf2 = tmp.0.join("tf2");
    // Place `gtasa` right at depth == MAX_SCAN_DEPTH (5): d1(1)/d2(2)/d3(3)/d4(4)/gtasa(5).
    // Its internal `main.scm` is at depth 6 (not traversed), yet `detect.dirs` MUST still find `gtasa`!
    let game_dir = tf2.join("d1/d2/d3/d4/gtasa");
    fs::create_dir_all(&game_dir).unwrap();
    fs::write(game_dir.join("main.scm"), b"GTASA-BOUNDARY").unwrap();

    let lib = Library::new(prefix.clone());
    let gzl = make_schema5_gzl(serde_json::json!({
        "schema": 5, "kind": "app", "id": "io.gizlet.pm-gtasa", "name": "GTA SA",
        "version": "1.0.0", "runtime": 1, "target": apps::device_target(), "tier": "lite",
        "runner": "github.com/gizlet/runtime-pm",
        "entry": "gtasa.sh",
        "assets": [{
            "name": "gamedata", "kind": "dir", "mount": "",
            "download": false, "required": true,
            "detect": [{
                "dirs": ["gtasa"],
                "files": ["main.scm"]
            }]
        }]
    }));
    let gzl_path = tmp.0.join("gtasa.gzl");
    fs::write(&gzl_path, &gzl).unwrap();
    lib.install(&gzl_path).unwrap();

    let mounted = MountedVolumes::from_volumes(vec![VolumeInfo {
        key: "uuid:DEPTH-CARD".into(),
        label: "DEPTH".into(),
        mount_root: fs::canonicalize(&tf2).unwrap(),
    }]);

    let summary = local_assets::scan_roots(&lib, &AssetRulesFile::default(), &[tf2.clone()], &mounted).unwrap();
    assert_eq!(summary.matched_games, 1, "dir rule at MAX_SCAN_DEPTH boundary must match");
    assert!(local_assets::load_bindings(&prefix).apps["io.gizlet.pm-gtasa"]["gamedata"]
        .path
        .ends_with("d1/d2/d3/d4/gtasa"));

    let cancel = std::sync::atomic::AtomicBool::new(false);
    let rematch = local_assets::scan_roots_with_options(
        &lib,
        &AssetRulesFile::default(),
        &[tf2],
        &mounted,
        local_assets::ScanMode::Rematch,
        &cancel,
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(rematch.matched_games, 1, "rematch from persisted file index must preserve boundary dir match");
}

#[cfg(unix)]
#[test]
fn cached_rematch_and_implicit_rematch_filter_skip_fifos_and_unindexed_volumes() {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let tmp = TempDir::new("fifo-and-rematch-filter");
    let prefix = tmp.0.join("data");
    let tf2 = tmp.0.join("tf2");
    let emmc = tmp.0.join("emmc");
    fs::create_dir_all(&tf2).unwrap();
    fs::create_dir_all(&emmc).unwrap();

    let mut tetris = vec![0u8; 32_768];
    tetris[308..314].copy_from_slice(b"TETRIS");
    let zip_path = tf2.join("Tetris.zip");
    fs::write(
        &zip_path,
        make_raw_zip(&[(b"tetris.gb", &tetris, 0x800, 8, 0o100644, None)]),
    )
    .unwrap();

    let lib = Library::new(prefix.clone());
    let gzl = make_schema5_gzl(serde_json::json!({
        "schema": 5, "kind": "app", "id": "io.gizlet.s.tetris", "name": "Tetris",
        "version": "0.2.0", "runtime": 1, "target": apps::device_target(), "tier": "lite",
        "runner": "github.com/gizlet/runtime-rag",
        "entry": "rom/tetris.gb",
        "assets": [{
            "name": "rom", "kind": "file", "mount": "rom/tetris.gb",
            "download": false, "required": true,
            "detect": [{ "extensions": [".gb"], "checks": [
                { "offset": 308, "equals": "TETRIS" },
                { "min_bytes": 32768, "max_bytes": 32768 }
            ]}]
        }]
    }));
    let gzl_path = tmp.0.join("tetris.gzl");
    fs::write(&gzl_path, &gzl).unwrap();
    lib.install(&gzl_path).unwrap();

    let tf2_vol = VolumeInfo {
        key: "uuid:INDEXED-TF2".into(),
        label: "TF2".into(),
        mount_root: fs::canonicalize(&tf2).unwrap(),
    };
    let emmc_vol = VolumeInfo {
        key: "uuid:UNINDEXED-EMMC".into(),
        label: "EMMC".into(),
        mount_root: fs::canonicalize(&emmc).unwrap(),
    };
    let mounted = MountedVolumes::from_volumes(vec![tf2_vol.clone(), emmc_vol.clone()]);

    // Index ONLY tf2, leaving emmc unindexed.
    local_assets::scan_roots(&lib, &AssetRulesFile::default(), &[tf2.clone()], &mounted).unwrap();
    let rematchable =
        MountedVolumes::filter_rematchable_roots(&prefix, vec![tf2_vol.clone(), emmc_vol]);
    assert_eq!(
        rematchable,
        vec![tf2_vol.mount_root],
        "implicit rematch filter must include indexed TF2 and exclude unindexed eMMC"
    );

    // Replace the previously indexed `.zip` with a named FIFO: Rematch MUST NOT hang and
    // must safely skip the FIFO and prune the stale binding.
    fs::remove_file(&zip_path).unwrap();
    let c_path = CString::new(zip_path.as_os_str().as_bytes()).unwrap();
    let rc = unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) };
    assert_eq!(rc, 0, "mkfifo should succeed in test tempdir");

    let cancel = std::sync::atomic::AtomicBool::new(false);
    let rematch = local_assets::scan_roots_with_options(
        &lib,
        &AssetRulesFile::default(),
        &[tf2],
        &mounted,
        local_assets::ScanMode::Rematch,
        &cancel,
        &mut |_| {},
    )
    .expect("rematch must skip FIFO without hanging");
    assert_eq!(rematch.matched_games, 0);
    assert!(
        !local_assets::load_bindings(&prefix)
            .apps
            .contains_key("io.gizlet.s.tetris"),
        "stale binding replaced by FIFO must be pruned"
    );
}

#[cfg(unix)]
#[test]
fn cached_rematch_rejects_symlink_ancestor_and_overlapping_fast_preserves_deep_scan() {
    use std::os::unix::fs::symlink;
    use std::sync::atomic::AtomicBool;

    let tmp = TempDir::new("symlink-ancestor-and-overlap");
    let prefix = tmp.0.join("data");
    let tf2 = tmp.0.join("tf2");
    let outside = tmp.0.join("outside_secret");
    fs::create_dir_all(tf2.join("Roms/GB")).unwrap();
    fs::create_dir_all(tf2.join("Roms/GBA")).unwrap();
    fs::create_dir_all(&outside).unwrap();

    let mut tetris = vec![0u8; 32_768];
    tetris[308..314].copy_from_slice(b"TETRIS");
    let tetris_zip = make_raw_zip(&[(b"tetris.gb", &tetris, 0x800, 8, 0o100644, None)]);
    fs::write(tf2.join("Roms/GB/Tetris.zip"), &tetris_zip).unwrap();
    fs::write(outside.join("Tetris.zip"), &tetris_zip).unwrap();

    let aria_rom = build_gba_rom(b"CASTLEVANIA2", b"A2CE", 4096);
    fs::write(
        tf2.join("Roms/GBA/0001.zip"),
        make_raw_zip(&[(b"0001.gba", &aria_rom, 0x800, 8, 0o100644, None)]),
    )
    .unwrap();

    let lib = Library::new(prefix.clone());
    for (id, name, mount, detect) in [
        (
            "io.gizlet.s.tetris",
            "Tetris",
            "rom/tetris.gb",
            serde_json::json!([{
                "extensions": [".gb"],
                "checks": [
                    { "offset": 308, "equals": "TETRIS" },
                    { "min_bytes": 32768, "max_bytes": 32768 }
                ]
            }]),
        ),
        (
            "io.gizlet.s.castlevania-aria-of-sorrow",
            "Castlevania: Aria of Sorrow",
            "rom/aria.gba",
            serde_json::json!([{
                "extensions": [".gba"],
                "checks": [
                    { "offset": 160, "equals": "CASTLEVANIA2" },
                    { "offset": 172, "equals": "A2CE" }
                ]
            }]),
        ),
    ] {
        let gzl = make_schema5_gzl(serde_json::json!({
            "schema": 5, "kind": "app", "id": id, "name": name,
            "version": "0.2.0", "runtime": 1, "target": apps::device_target(), "tier": "lite",
            "runner": "github.com/gizlet/runtime-rag",
            "entry": mount,
            "assets": [{
                "name": "rom", "kind": "file", "mount": mount,
                "download": false, "required": true, "detect": detect
            }]
        }));
        let p = tmp.0.join(format!("{id}.gzl"));
        fs::write(&p, &gzl).unwrap();
        lib.install(&p).unwrap();
    }

    let mounted = MountedVolumes::from_volumes(vec![VolumeInfo {
        key: "uuid:SEC-OVERLAP".into(),
        label: "SEC".into(),
        mount_root: fs::canonicalize(&tf2).unwrap(),
    }]);

    // 1) Initial Fast scan indexes `Roms/GB/Tetris.zip` and `Roms/GBA/0001.zip`.
    local_assets::scan_roots(&lib, &AssetRulesFile::default(), &[tf2.clone()], &mounted).unwrap();
    assert!(local_assets::load_bindings(&prefix).apps.contains_key("io.gizlet.s.tetris"));

    // 2) Replace ancestor directory `Roms/GB` with a symlink pointing OUTSIDE the volume:
    //    Rematch MUST reject `Roms/GB/Tetris.zip` via `openat(..., O_NOFOLLOW)` and prune its binding!
    fs::remove_dir_all(tf2.join("Roms/GB")).unwrap();
    symlink(&outside, tf2.join("Roms/GB")).unwrap();

    let cancel = AtomicBool::new(false);
    let rematch = local_assets::scan_roots_with_options(
        &lib,
        &AssetRulesFile::default(),
        &[tf2.clone()],
        &mounted,
        local_assets::ScanMode::Rematch,
        &cancel,
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(rematch.matched_games, 0, "symlink ancestor must NEVER be followed during cached rematch");
    assert!(
        !local_assets::load_bindings(&prefix).apps.contains_key("io.gizlet.s.tetris"),
        "binding whose ancestor became a symlink must be pruned"
    );

    // 3) Simulate a Deep scan committing `0001.zip` WHILE an overlapping Fast scan is mid-flight:
    //    when Fast scan finishes and commits, `0001.zip` MUST remain preserved and bound!
    let prefix_deep = prefix.clone();
    let tf2_deep = tf2.clone();
    let mounted_deep = mounted.clone();
    let injected = AtomicBool::new(false);
    local_assets::scan_roots_with_options(
        &lib,
        &AssetRulesFile::default(),
        &[tf2],
        &mounted,
        local_assets::ScanMode::Fast,
        &cancel,
        &mut |_| {
            if !injected.swap(true, std::sync::atomic::Ordering::SeqCst) {
                let lib_d = Library::new(prefix_deep.clone());
                let c = AtomicBool::new(false);
                local_assets::scan_roots_with_options(
                    &lib_d,
                    &AssetRulesFile::default(),
                    std::slice::from_ref(&tf2_deep),
                    &mounted_deep,
                    local_assets::ScanMode::Deep,
                    &c,
                    &mut |_| {},
                )
                .unwrap();
            }
        },
    )
    .unwrap();

    let final_bindings = local_assets::load_bindings(&prefix);
    assert!(
        final_bindings
            .apps
            .get("io.gizlet.s.castlevania-aria-of-sorrow")
            .and_then(|s| s.get("rom"))
            .is_some_and(|b| b.path.ends_with("0001.zip")),
        "overlapping Fast scan must preserve concurrent Deep-scan discovery `0001.zip`: {final_bindings:?}"
    );
}

#[test]
fn mega_directory_uses_name_first_filter_in_fast_mode_and_preserves_deep_bare_rom() {
    use std::sync::atomic::AtomicBool;

    let tmp = TempDir::new("mega-dir-bare-roms");
    let prefix = tmp.0.join("data");
    let tf2 = tmp.0.join("tf2");
    let mega = tf2.join("Roms/FC/mega");
    fs::create_dir_all(&mega).unwrap();

    // Populate >256 bare `.gb` files in one flat directory (simulating a 4,000+ file FAT32 folder):
    // - 270 unrelated files
    // - 1 named `Tetris.gb` (matched by Fast mode)
    // - 1 unnamed `9999.gb` (only matched by Deep mode, then preserved by subsequent Fast/Rematch)
    for i in 0..270 {
        fs::write(mega.join(format!("noise_{i:04}.gb")), b"NOISE").unwrap();
    }
    let mut tetris = vec![0u8; 32_768];
    tetris[308..314].copy_from_slice(b"TETRIS");
    fs::write(mega.join("Tetris.gb"), &tetris).unwrap();

    let mut kirby = vec![0u8; 32_768];
    kirby[308..313].copy_from_slice(b"KIRBY");
    fs::write(mega.join("9999.gb"), &kirby).unwrap();

    let lib = Library::new(prefix.clone());
    for (id, name, magic) in [
        ("io.gizlet.s.tetris", "Tetris", "TETRIS"),
        ("io.gizlet.s.kirby", "Kirby", "KIRBY"),
    ] {
        let gzl = make_schema5_gzl(serde_json::json!({
            "schema": 5, "kind": "app", "id": id, "name": name,
            "version": "0.2.0", "runtime": 1, "target": apps::device_target(), "tier": "lite",
            "runner": "github.com/gizlet/runtime-rag",
            "entry": "rom/game.gb",
            "assets": [{
                "name": "rom", "kind": "file", "mount": "rom/game.gb",
                "download": false, "required": true,
                "detect": [{ "extensions": [".gb"], "checks": [
                    { "offset": 308, "equals": magic },
                    { "min_bytes": 32768, "max_bytes": 32768 }
                ]}]
            }]
        }));
        let p = tmp.0.join(format!("{id}.gzl"));
        fs::write(&p, &gzl).unwrap();
        lib.install(&p).unwrap();
    }

    let mounted = MountedVolumes::from_volumes(vec![VolumeInfo {
        key: "uuid:MEGA-FAT32".into(),
        label: "MEGA".into(),
        mount_root: fs::canonicalize(&tf2).unwrap(),
    }]);

    // 1) Pure filename index writes `s == 0` (zero `lstat` during walk); Fast scan finds named `Tetris.gb`
    //    and skips the 270 noise files + unnamed `9999.gb` in the mega directory.
    let fast = local_assets::scan_roots(&lib, &AssetRulesFile::default(), &[tf2.clone()], &mounted).unwrap();
    assert_eq!(fast.files_visited, 272);
    assert_eq!(fast.matched_games, 1);
    let idx_cache = local_assets::file_index::load_volume_file_index(&prefix, "uuid:MEGA-FAT32").unwrap();
    assert!(idx_cache.files.iter().all(|e| e.s == 0 && e.m == 0));

    // 2) Deep scan finds unnamed `9999.gb` inside the mega directory too.
    let cancel = AtomicBool::new(false);
    let deep = local_assets::scan_roots_with_options(
        &lib,
        &AssetRulesFile::default(),
        &[tf2.clone()],
        &mounted,
        local_assets::ScanMode::Deep,
        &cancel,
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(deep.matched_games, 2);

    // 3) Subsequent Fast scan & Rematch preserve & revalidate `9999.gb`.
    let fast2 = local_assets::scan_roots(&lib, &AssetRulesFile::default(), &[tf2], &mounted).unwrap();
    assert_eq!(fast2.matched_games, 2);
    let bindings = local_assets::load_bindings(&prefix);
    assert!(bindings.apps["io.gizlet.s.tetris"]["rom"].path.ends_with("Tetris.gb"));
    assert!(bindings.apps["io.gizlet.s.kirby"]["rom"].path.ends_with("9999.gb"));
}

#[test]
fn local_asset_rules_v2_install_update_uninstall_and_cli_offline_noop() {
    let tmp = TempDir::new("rules-v2-e2e");
    let prefix = tmp.0.join("prefix");
    let tf2 = tmp.0.join("tf2");
    fs::create_dir_all(&tf2).unwrap();
    fs::write(tf2.join("game-v1.bin"), b"V1").unwrap();
    let lib = Library::new(prefix.clone());
    let store = Store::new(&lib);
    let app_id = "io.gizlet.rules-e2e";

    // Seed an external entry for the same `(id, asset)` slot (omitting `source`).
    let rules_path = local_assets::rules_path(&prefix);
    fs::create_dir_all(rules_path.parent().unwrap()).unwrap();
    fs::write(
        &rules_path,
        serde_json::json!({
            "schema": 2,
            "updated_at": "2026-12-19T00:00:00Z",
            "entries": [{
                "repo": "gizlet.io/ext/rules-e2e",
                "id": app_id,
                "name": "External Rule",
                "asset": "rom",
                "kind": "file",
                "detect": [{ "extensions": [".bin"], "checks": [{ "offset": 0, "equals": "EXT" }] }]
            }]
        })
        .to_string(),
    )
    .unwrap();

    // Install v1 via `Store::install_file`.
    let gzl_v1 = make_schema5_gzl(serde_json::json!({
        "schema": 5, "kind": "app", "id": app_id, "name": "Rules E2E",
        "version": "1.0.0", "runtime": 1, "target": apps::device_target(), "tier": "lite",
        "entry": "bin/run",
        "assets": [{
            "name": "rom", "kind": "file", "mount": "rom.bin", "download": false, "required": true,
            "detect": [{ "extensions": [".bin"], "checks": [{ "offset": 0, "equals": "V1" }] }]
        }]
    }));
    let p_v1 = tmp.0.join("v1.gzl");
    fs::write(&p_v1, &gzl_v1).unwrap();
    store.install_file(&lib, &p_v1).unwrap();

    let after_v1 = local_assets::load_rules(&prefix);
    assert_eq!(after_v1.entries.len(), 2);
    assert_eq!(after_v1.entries[0].source, AssetRuleSource::Installed);
    assert_eq!(after_v1.entries[1].source, AssetRuleSource::External);

    // Update to v2 dropping `detect` on `rom`.
    let gzl_v2 = make_schema5_gzl(serde_json::json!({
        "schema": 5, "kind": "app", "id": app_id, "name": "Rules E2E",
        "version": "2.0.0", "runtime": 1, "target": apps::device_target(), "tier": "lite",
        "entry": "bin/run",
        "assets": [{
            "name": "rom", "kind": "file", "mount": "rom.bin", "download": false, "required": false
        }]
    }));
    let p_v2 = tmp.0.join("v2.gzl");
    fs::write(&p_v2, &gzl_v2).unwrap();
    store.install_file(&lib, &p_v2).unwrap();
    let after_v2 = local_assets::load_rules(&prefix);
    assert_eq!(after_v2.entries.len(), 1);
    assert_eq!(after_v2.entries[0].source, AssetRuleSource::External);

    // Re-install v1, then uninstall -> only installed entry removed, external preserved.
    store.install_file(&lib, &p_v1).unwrap();
    assert_eq!(local_assets::load_rules(&prefix).entries.len(), 2);
    store.uninstall(&lib, app_id).unwrap();
    let after_uninstall = local_assets::load_rules(&prefix);
    assert_eq!(after_uninstall.entries.len(), 1);
    assert_eq!(after_uninstall.entries[0].source, AssetRuleSource::External);

    // CLI `--offline` remains accepted as a harmless no-op (under `--features gizlet-os`,
    // `gizlet assets` requires root / Launcher privilege separation, so skip subprocess in
    // unprivileged Linux Bazel test sandboxes).
    let _ = &tf2;
    #[cfg(not(feature = "gizlet-os"))]
    {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_gizlet-cli"))
            .env("GIZLET_PREFIX", &prefix)
            .args(["assets", "scan", "--offline", "--root"])
            .arg(&tf2)
            .arg("--json")
            .output()
            .expect("run gizlet-cli");
        assert!(
            output.status.success(),
            "CLI `assets scan --offline` must remain a harmless no-op: stderr={}",
            String::from_utf8_lossy(&output.stderr)
        );
        let summary: serde_json::Value =
            serde_json::from_slice(&output.stdout).expect("valid JSON scan summary");
        assert_eq!(summary["volumes_updated"], 1);
    }
}

/// Store pre-download ROM readiness probe: read-only, zero storage walk, and states
/// `NotRequired` / `Unindexed` / `Ready` / `Missing` (detect + manual-only) / `Offline`.
#[test]
fn store_pre_download_probe_reports_readiness_without_scanning_or_writing() {
    use gizlet_packages::local_assets::StoreAssetReadiness;
    use std::sync::atomic::AtomicBool;

    let spec = |v: serde_json::Value| -> gizlet_packages::store::AssetSpec { serde_json::from_value(v).unwrap() };
    let tetris_slot = spec(serde_json::json!({
        "name": "rom", "title": "ROM", "kind": "file", "mount": "rom/tetris.gb",
        "download": false, "required": true,
        "detect": [{ "extensions": [".gb"], "checks": [
            { "offset": 308, "equals": "TETRIS" },
            { "min_bytes": 32768, "max_bytes": 32768 }
        ]}]
    }));
    let absent_slot = spec(serde_json::json!({
        "name": "rom", "title": "ROM", "kind": "file", "mount": "rom/zelda.gb",
        "download": false, "required": true,
        "detect": [{ "extensions": [".gb"], "checks": [{ "offset": 308, "equals": "ZELDA" }] }]
    }));
    let manual_slot = spec(serde_json::json!({
        "name": "data", "title": "Game Data", "kind": "dir", "mount": "data",
        "download": false, "required": true
    }));
    let hosted_slot = spec(serde_json::json!({
        "name": "pack", "kind": "dir", "mount": "pack", "download": true, "required": true,
        "size": 10, "sha256": "00", "url": "https://example.invalid/pack.gzla"
    }));
    let zh = BTreeMap::from([("zh-CN".to_string(), "俄罗斯方块".to_string())]);
    let no_names = BTreeMap::new();

    let tmp = TempDir::new("store-probe");
    let prefix = tmp.0.join("data");
    let tf2 = tmp.0.join("tf2");
    fs::create_dir_all(tf2.join("Roms/GB")).unwrap();
    let mut tetris = vec![0u8; 32_768];
    tetris[308..314].copy_from_slice(b"TETRIS");
    fs::write(
        tf2.join("Roms/GB/俄罗斯方块.zip"),
        make_raw_zip(&[(b"tetris.gb", &tetris, 0x800, 8, 0o100644, None)]),
    )
    .unwrap();
    let mounted = MountedVolumes::from_volumes(vec![VolumeInfo {
        key: "uuid:PROBE".into(),
        label: "MY_CARD".into(),
        mount_root: fs::canonicalize(&tf2).unwrap(),
    }]);
    let cancel = AtomicBool::new(false);
    let probe = |id: &str, name: &str, names: &BTreeMap<String, String>, assets: &[gizlet_packages::store::AssetSpec], m: &MountedVolumes| {
        local_assets::probe_store_package_readiness(&prefix, id, name, names, assets, m, "en", &cancel)
    };

    // 1) Hosted-only packages need nothing local.
    assert_eq!(
        probe("io.gizlet.s.hosted", "Hosted", &no_names, std::slice::from_ref(&hosted_slot), &mounted),
        Some(StoreAssetReadiness::NotRequired)
    );
    // 2) Nothing indexed yet: the probe cannot look, and never walks the card itself.
    assert_eq!(
        probe("io.gizlet.s.tetris", "Tetris", &zh, std::slice::from_ref(&tetris_slot), &mounted),
        Some(StoreAssetReadiness::Unindexed { slot_title: "ROM".into() })
    );
    assert!(!prefix.join("device/store/asset-index.json").exists(), "probe must never write the index");
    assert!(!prefix.join("device/store/asset-bindings.json").exists(), "probe must never write bindings");

    // 3) Index the card once (no games installed, no rules): the probe now matches from the cached file index.
    let lib = Library::new(prefix.clone());
    local_assets::scan_roots_with_options(
        &lib,
        &AssetRulesFile::default(),
        &[tf2.clone()],
        &mounted,
        local_assets::ScanMode::Fast,
        &cancel,
        &mut |_| {},
    )
    .unwrap();
    let bindings_before = fs::read(prefix.join("device/store/asset-bindings.json")).ok();
    let index_before = fs::read(prefix.join("device/store/asset-index.json")).ok();
    assert_eq!(
        probe("io.gizlet.s.tetris", "Tetris", &zh, std::slice::from_ref(&tetris_slot), &mounted),
        Some(StoreAssetReadiness::Ready { volume_label: "MY_CARD".into() })
    );
    assert_eq!(fs::read(prefix.join("device/store/asset-bindings.json")).ok(), bindings_before);
    assert_eq!(fs::read(prefix.join("device/store/asset-index.json")).ok(), index_before);

    // 4) A ROM that is not on the indexed card, and a slot with no detect rules.
    assert_eq!(
        probe("io.gizlet.s.zelda", "Zelda", &no_names, std::slice::from_ref(&absent_slot), &mounted),
        Some(StoreAssetReadiness::Missing { slot_title: "ROM".into(), manual_only: false })
    );
    assert_eq!(
        probe("io.gizlet.s.manual", "Manual", &no_names, std::slice::from_ref(&manual_slot), &mounted),
        Some(StoreAssetReadiness::Missing { slot_title: "Game Data".into(), manual_only: true })
    );

    // 5) Once a scan recorded the match, pulling the card reports it as needing that card.
    let rules = AssetRulesFile {
        schema: RULES_SCHEMA_VERSION,
        updated_at: String::new(),
        entries: vec![AssetRuleEntry {
            source: AssetRuleSource::External,
            repo: "gizlet.io/store/tetris".into(),
            id: "io.gizlet.s.tetris".into(),
            name: "Tetris".into(),
            names: zh.clone(),
            asset: "rom".into(),
            kind: AssetKind::File,
            mount: "rom/tetris.gb".into(),
            required: true,
            download: false,
            detect: tetris_slot.detect.clone(),
        }],
    };
    local_assets::scan_roots_with_options(
        &lib,
        &rules,
        &[tf2.clone()],
        &mounted,
        local_assets::ScanMode::Fast,
        &cancel,
        &mut |_| {},
    )
    .unwrap();
    let unplugged = MountedVolumes::from_volumes(Vec::new());
    assert_eq!(
        probe("io.gizlet.s.tetris", "Tetris", &zh, std::slice::from_ref(&tetris_slot), &unplugged),
        Some(StoreAssetReadiness::Offline { slot_title: "ROM".into(), volume_label: "MY_CARD".into() })
    );

    // A different release can reuse the app ID and slot name but require a different ROM.
    // Neither a cached hit nor the automatic binding from the old release proves a match.
    let preview = |slot: &gizlet_packages::store::AssetSpec| {
        probe("io.gizlet.s.tetris", "Tetris", &zh, std::slice::from_ref(slot), &mounted)
    };
    let old_version = serde_json::json!({
        "schema": 5, "kind": "app", "id": "io.gizlet.s.tetris", "name": "Tetris",
        "version": "1.0.0", "runtime": 1, "target": apps::device_target(), "tier": "lite",
        "entry": "rom/tetris.gb", "assets": [{
            "name": "rom", "kind": "file", "mount": "rom/tetris.gb", "required": true,
            "download": false, "detect": tetris_slot.detect
        }]
    });
    let mut manifest = apps::Manifest::parse(&old_version.to_string()).unwrap();
    let mut revision = tetris_slot.clone();
    revision.detect = absent_slot.detect.clone();
    // A previous scan can suggest which card to check, but only after reinsertion
    // can the probe confirm the selected version's ROM. The old version still works.
    assert_eq!(
        probe("io.gizlet.s.tetris", "Tetris", &zh, std::slice::from_ref(&revision), &unplugged),
        Some(StoreAssetReadiness::Offline { slot_title: "ROM".into(), volume_label: "MY_CARD".into() })
    );
    let missing = Some(StoreAssetReadiness::Missing { slot_title: "ROM".into(), manual_only: false });
    assert_eq!(preview(&revision), missing, "an old index entry cannot satisfy a new rule");
    assert_eq!(preview(&tetris_slot), Some(StoreAssetReadiness::Ready { volume_label: "MY_CARD".into() }));
    assert_eq!(local_assets::bind_installed_app_from_cache(&prefix, &manifest, &mounted).unwrap(), 1);
    let original_binding = fs::read(local_assets::bindings_path(&prefix)).unwrap();
    assert_eq!(preview(&revision), missing, "a prior auto binding cannot bypass the new rule");
    assert_eq!(fs::read(local_assets::bindings_path(&prefix)).unwrap(), original_binding);
    manifest.assets[0].detect = revision.detect;
    assert_eq!(local_assets::bind_installed_app_from_cache(&prefix, &manifest, &mounted).unwrap(), 0);
    assert!(local_assets::load_bindings(&prefix).apps.get(&manifest.id).and_then(|s| s.get("rom")).is_none());

    // 5b) A preserved manual binding whose file is gone is kept by installs, so the game would
    //     not start even though the card still holds a matching ROM: report it as missing.
    let mut broken = local_assets::AssetBindings::default();
    broken.apps.entry("io.gizlet.s.tetris".into()).or_default().insert(
        "rom".into(),
        local_assets::SlotBinding {
            mode: BindingMode::Manual,
            kind: AssetKind::File,
            volume: Some("uuid:PROBE".into()),
            volume_root: Some(fs::canonicalize(&tf2).unwrap().to_string_lossy().into_owned()),
            path: fs::canonicalize(&tf2).unwrap().join("gone.gb").to_string_lossy().into_owned(),
            zip_entry: None,
            zip_entry_b64: None,
        },
    );
    fs::write(prefix.join("device/store/asset-bindings.json"), serde_json::to_vec(&broken).unwrap()).unwrap();
    assert_eq!(
        probe("io.gizlet.s.tetris", "Tetris", &zh, std::slice::from_ref(&tetris_slot), &mounted),
        Some(StoreAssetReadiness::Missing { slot_title: "ROM".into(), manual_only: true })
    );

    // 6) Cancellation (leaving the page) yields no result.
    cancel.store(true, Ordering::Release);
    assert_eq!(
        probe("io.gizlet.s.zelda", "Zelda", &no_names, std::slice::from_ref(&absent_slot), &mounted),
        None
    );
}

/// Two cards hold the same ROM: card A's match is cached but A is unplugged, card B is inserted
/// with only its filename index. The Store probe promises Ready on B, so installing must bind B.
#[test]
fn install_binds_inserted_card_over_cached_match_on_unplugged_card() {
    use gizlet_packages::local_assets::StoreAssetReadiness;
    use std::sync::atomic::AtomicBool;

    let tmp = TempDir::new("two-card-probe-install");
    let prefix = tmp.0.join("data");
    let mut tetris = vec![0u8; 32_768];
    tetris[308..314].copy_from_slice(b"TETRIS");
    let mut cards = Vec::new();
    for (key, label) in [("uuid:CARD-A", "CARD_A"), ("uuid:CARD-B", "CARD_B")] {
        let dir = tmp.0.join(label);
        fs::create_dir_all(dir.join("Roms/GB")).unwrap();
        fs::write(
            dir.join("Roms/GB/俄罗斯方块.zip"),
            make_raw_zip(&[(b"tetris.gb", &tetris, 0x800, 8, 0o100644, None)]),
        )
        .unwrap();
        let mounted = MountedVolumes::from_volumes(vec![VolumeInfo {
            key: key.into(),
            label: label.into(),
            mount_root: fs::canonicalize(&dir).unwrap(),
        }]);
        cards.push((dir, mounted));
    }
    let detect = serde_json::json!([{ "extensions": [".gb"], "checks": [
        { "offset": 308, "equals": "TETRIS" },
        { "min_bytes": 32768, "max_bytes": 32768 }
    ]}]);
    let detect_rules: Vec<DetectRule> = serde_json::from_value(detect.clone()).unwrap();
    let zh = BTreeMap::from([("zh-CN".to_string(), "俄罗斯方块".to_string())]);
    let lib = Library::new(prefix.clone());
    let cancel = AtomicBool::new(false);

    // Card B: filename index only (scanned before the game's rule was known).
    local_assets::scan_roots_with_options(
        &lib, &AssetRulesFile::default(), &[cards[1].0.clone()], &cards[1].1,
        local_assets::ScanMode::Fast, &cancel, &mut |_| {},
    )
    .unwrap();
    // Card A: scanned with the rule, so its match is cached; then it is pulled out.
    let rules = AssetRulesFile {
        schema: RULES_SCHEMA_VERSION,
        updated_at: String::new(),
        entries: vec![AssetRuleEntry {
            source: AssetRuleSource::External,
            repo: "gizlet.io/store/tetris".into(),
            id: "io.gizlet.s.tetris".into(),
            name: "Tetris".into(),
            names: zh.clone(),
            asset: "rom".into(),
            kind: AssetKind::File,
            mount: "rom/tetris.gb".into(),
            required: true,
            download: false,
            detect: detect_rules.clone(),
        }],
    };
    local_assets::scan_roots_with_options(
        &lib, &rules, &[cards[0].0.clone()], &cards[0].1,
        local_assets::ScanMode::Fast, &cancel, &mut |_| {},
    )
    .unwrap();
    let index = local_assets::load_index(&prefix);
    assert!(index.volumes.contains_key("uuid:CARD-B"), "card B's index must survive scanning card A");
    let only_b = &cards[1].1;

    let slot: gizlet_packages::store::AssetSpec = serde_json::from_value(serde_json::json!({
        "name": "rom", "title": "ROM", "kind": "file", "mount": "rom/tetris.gb",
        "download": false, "required": true, "detect": detect
    }))
    .unwrap();
    assert_eq!(
        local_assets::probe_store_package_readiness(
            &prefix, "io.gizlet.s.tetris", "Tetris", &zh, std::slice::from_ref(&slot), only_b, "en", &cancel,
        ),
        Some(StoreAssetReadiness::Ready { volume_label: "CARD_B".into() })
    );

    let gzl = make_schema5_gzl(serde_json::json!({
        "schema": 5, "kind": "app", "id": "io.gizlet.s.tetris", "name": "Tetris",
        "names": { "zh-CN": "俄罗斯方块" },
        "version": "0.2.0", "runtime": 1, "target": apps::device_target(), "tier": "lite",
        "runner": "github.com/gizlet/runtime-rag",
        "entry": "rom/tetris.gb",
        "assets": [{
            "name": "rom", "kind": "file", "mount": "rom/tetris.gb",
            "download": false, "required": true, "detect": detect
        }]
    }));
    let gzl_path = tmp.0.join("tetris.gzl");
    fs::write(&gzl_path, &gzl).unwrap();
    let app = lib.install(&gzl_path).unwrap();
    let bound = local_assets::bind_installed_app_from_cache(&prefix, &app.manifest, only_b).unwrap();
    assert_eq!(bound, 1, "one slot bound, not counted twice");
    let binding = &local_assets::load_bindings(&prefix).apps["io.gizlet.s.tetris"]["rom"];
    assert_eq!(binding.volume.as_deref(), Some("uuid:CARD-B"), "install must use the inserted card's copy");
    assert!(local_assets::check_launch_readiness(&lib, &app, only_b).is_ok());
}

/// A card held two copies of a ROM and the preferred one was deleted after the scan: the Store
/// probe and installing must both settle on the surviving copy, never on the deleted path.
#[test]
fn deleted_preferred_match_falls_back_to_surviving_copy_for_probe_and_install() {
    use gizlet_packages::local_assets::StoreAssetReadiness;
    use std::sync::atomic::AtomicBool;

    let tmp = TempDir::new("deleted-preferred-match");
    let prefix = tmp.0.join("data");
    let card = tmp.0.join("card");
    fs::create_dir_all(card.join("Roms/GB")).unwrap();
    let mut tetris = vec![0u8; 32_768];
    tetris[308..314].copy_from_slice(b"TETRIS");
    for name in ["a-俄罗斯方块.zip", "b-俄罗斯方块.zip"] {
        fs::write(
            card.join("Roms/GB").join(name),
            make_raw_zip(&[(b"tetris.gb", &tetris, 0x800, 8, 0o100644, None)]),
        )
        .unwrap();
    }
    let mounted = MountedVolumes::from_volumes(vec![VolumeInfo {
        key: "uuid:TWO-COPIES".into(),
        label: "MY_CARD".into(),
        mount_root: fs::canonicalize(&card).unwrap(),
    }]);
    let detect = serde_json::json!([{ "extensions": [".gb"], "checks": [
        { "offset": 308, "equals": "TETRIS" },
        { "min_bytes": 32768, "max_bytes": 32768 }
    ]}]);
    let zh = BTreeMap::from([("zh-CN".to_string(), "俄罗斯方块".to_string())]);
    let rules = AssetRulesFile {
        schema: RULES_SCHEMA_VERSION,
        updated_at: String::new(),
        entries: vec![AssetRuleEntry {
            source: AssetRuleSource::External,
            repo: "gizlet.io/store/tetris".into(),
            id: "io.gizlet.s.tetris".into(),
            name: "Tetris".into(),
            names: zh.clone(),
            asset: "rom".into(),
            kind: AssetKind::File,
            mount: "rom/tetris.gb".into(),
            required: true,
            download: false,
            detect: serde_json::from_value(detect.clone()).unwrap(),
        }],
    };
    let lib = Library::new(prefix.clone());
    let cancel = AtomicBool::new(false);
    local_assets::scan_roots_with_options(
        &lib, &rules, &[card.clone()], &mounted, local_assets::ScanMode::Fast, &cancel, &mut |_| {},
    )
    .unwrap();
    let index = local_assets::load_index(&prefix);
    let cached = &index.volumes["uuid:TWO-COPIES"].matches["io.gizlet.s.tetris"]["rom"];
    assert_eq!(cached.len(), 2, "the scan must record both copies");
    fs::remove_file(card.join("Roms/GB/a-俄罗斯方块.zip")).unwrap();

    let slot: gizlet_packages::store::AssetSpec = serde_json::from_value(serde_json::json!({
        "name": "rom", "title": "ROM", "kind": "file", "mount": "rom/tetris.gb",
        "download": false, "required": true, "detect": detect
    }))
    .unwrap();
    assert_eq!(
        local_assets::probe_store_package_readiness(
            &prefix, "io.gizlet.s.tetris", "Tetris", &zh, std::slice::from_ref(&slot), &mounted, "en", &cancel,
        ),
        Some(StoreAssetReadiness::Ready { volume_label: "MY_CARD".into() })
    );

    let gzl = make_schema5_gzl(serde_json::json!({
        "schema": 5, "kind": "app", "id": "io.gizlet.s.tetris", "name": "Tetris",
        "version": "0.2.0", "runtime": 1, "target": apps::device_target(), "tier": "lite",
        "runner": "github.com/gizlet/runtime-rag",
        "entry": "rom/tetris.gb",
        "assets": [{
            "name": "rom", "kind": "file", "mount": "rom/tetris.gb",
            "download": false, "required": true, "detect": detect
        }]
    }));
    let gzl_path = tmp.0.join("tetris.gzl");
    fs::write(&gzl_path, &gzl).unwrap();
    let app = lib.install(&gzl_path).unwrap();
    local_assets::bind_installed_app_from_cache(&prefix, &app.manifest, &mounted).unwrap();
    let binding = &local_assets::load_bindings(&prefix).apps["io.gizlet.s.tetris"]["rom"];
    assert!(binding.path.ends_with("b-俄罗斯方块.zip"), "install must bind the surviving copy: {}", binding.path);
    assert!(local_assets::check_launch_readiness(&lib, &app, &mounted).is_ok());
}

#[test]
fn prepare_launch_dynamically_preserves_entry_extension_and_arcade_stem() {
    let tmp = TempDir::new("schema5-dynamic-entry");
    let prefix = tmp.0.join("data");
    let card = tmp.0.join("tf2");
    fs::create_dir_all(card.join("Roms/PS")).unwrap();
    fs::create_dir_all(card.join("Roms/fbneo")).unwrap();
    fs::create_dir_all(card.join("BIOS")).unwrap();

    let psx_pbp = card.join("Roms/PS/放浪冒险谭.PBP");
    let psx_chd = card.join("Roms/PS/FF7.CHD");
    let psx_bios = card.join("BIOS/SCPH-5501.ROM");
    let arcade_sf = card.join("Roms/fbneo/SFIII3.ZIP");
    let arcade_kof = card.join("Roms/fbneo/拳皇98.7Z");
    let native_rom = card.join("Roms/PS/custom.bin");
    let arcade_zip_bytes = make_raw_zip(&[
        (b"10", b"CPS3_CHIP_10", 0x800, 0, 0o100644, None),
        (b"20", b"CPS3_CHIP_20", 0x800, 0, 0o100644, None),
    ]);
    fs::write(&psx_pbp, b"\x00PBP_EBOOT").unwrap();
    fs::write(&psx_chd, b"MComprHD_CHD").unwrap();
    fs::write(&psx_bios, b"BIOS_BYTES").unwrap();
    fs::write(&arcade_sf, &arcade_zip_bytes).unwrap();
    fs::write(&arcade_kof, b"7z\xbc\xaf\x27\x1cKOF98").unwrap();
    fs::write(&native_rom, b"NATIVE_BIN").unwrap();

    let lib = Library::new(prefix.clone());
    let mounted = MountedVolumes::from_volumes(vec![VolumeInfo {
        key: "uuid:DYN-ENTRY".into(),
        label: "TF2".into(),
        mount_root: fs::canonicalize(&card).unwrap(),
    }]);

    // 1) Legacy PSX shell / Store descriptor declaring `rom/game.chd` + non-entry `bios/scph5501.bin`
    //    bound to a `.PBP` ROM and `.ROM` BIOS: only the entry-backing `rom` slot remaps.
    let psx_id = "io.gizlet.rom.psx.legacy01";
    let psx_gzl = make_schema5_gzl(serde_json::json!({
        "schema": 5, "kind": "app", "id": psx_id, "name": "Vagrant Story",
        "platform": "psx", "version": "0.0.0-direct", "runtime": 1,
        "target": apps::device_target(), "tier": "lite",
        "runner": "github.com/gizlet/runtime-psx",
        "entry": "rom/game.chd",
        "assets": [
            { "name": "rom", "kind": "file", "mount": "rom/game.chd", "download": false, "required": true },
            { "name": "bios", "kind": "file", "mount": "bios/scph5501.bin", "download": false, "required": false }
        ]
    }));
    let psx_gzl_path = tmp.0.join("psx.gzl");
    fs::write(&psx_gzl_path, &psx_gzl).unwrap();
    let psx_app = lib.install(&psx_gzl_path).unwrap();
    local_assets::manual_bind(&lib, psx_id, "rom", &psx_pbp, &mounted).unwrap();
    local_assets::manual_bind(&lib, psx_id, "bios", &psx_bios, &mounted).unwrap();

    let prep_pbp = local_assets::prepare_launch(&lib, &psx_app, &mounted, false).unwrap();
    assert_eq!(prep_pbp.effective_entry.as_deref(), Some("rom/game.pbp"));
    let plan_pbp = prep_pbp.mount_plan.expect("dynamic PSX remap produces MountPlan");
    let view_dir = std::path::PathBuf::from(local_assets::APP_VIEW_ROOT).join(psx_id);
    assert_eq!(plan_pbp.overlay_view_dir.as_deref(), Some(view_dir.as_path()));
    assert!(
        plan_pbp.binds.iter().any(|b| b.target == view_dir.join("rom/game.pbp")),
        "entry ROM must bind to remapped rom/game.pbp inside app view: {:?}",
        plan_pbp.binds
    );
    assert!(
        plan_pbp.binds.iter().any(|b| b.target == view_dir.join("bios/scph5501.bin")),
        "non-entry BIOS slot must keep exact declared filename bios/scph5501.bin: {:?}",
        plan_pbp.binds
    );
    let env_map: BTreeMap<String, String> = prep_pbp.envs.into_iter().collect();
    let assets_json: serde_json::Value =
        serde_json::from_str(&env_map[local_assets::ENV_ASSETS_JSON]).unwrap();
    let rom_env = assets_json
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["name"] == "rom")
        .unwrap();
    assert_eq!(rom_env["mount"], "rom/game.pbp");
    let bios_env = assets_json
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["name"] == "bios")
        .unwrap();
    assert_eq!(bios_env["mount"], "bios/scph5501.bin");

    // 2) Same PSX package re-bound to `.CHD` (matching declared extension): zero remap, no view.
    local_assets::manual_bind(&lib, psx_id, "rom", &psx_chd, &mounted).unwrap();
    let prep_chd = local_assets::prepare_launch(&lib, &psx_app, &mounted, false).unwrap();
    assert_eq!(prep_chd.effective_entry, None);
    let plan_chd = prep_chd.mount_plan.expect("mount plan");
    assert_eq!(plan_chd.overlay_view_dir, None);
    assert!(plan_chd.binds.iter().any(|b| b.target == psx_app.dir.join("rom/game.chd")));

    // 3) Legacy broken arcade shell (`platform = "fbneo"`, `entry = "rom/game.zip"`) bound to
    //    `SFIII3.ZIP`: self-heals dynamically to `rom/sfiii3.zip`.
    let fbneo_id = "io.gizlet.rom.fbneo.legacy01";
    let fbneo_gzl = make_schema5_gzl(serde_json::json!({
        "schema": 5, "kind": "app", "id": fbneo_id, "name": "SFIII3",
        "platform": "fbneo", "version": "0.0.0-direct", "runtime": 1,
        "target": apps::device_target(), "tier": "lite",
        "runner": "github.com/gizlet/runtime-fbneo",
        "args": ["--core", "fbneo"],
        "entry": "rom/game.zip",
        "assets": [
            { "name": "rom", "kind": "file", "mount": "rom/game.zip", "download": false, "required": true }
        ]
    }));
    let fbneo_gzl_path = tmp.0.join("fbneo.gzl");
    fs::write(&fbneo_gzl_path, &fbneo_gzl).unwrap();
    let fbneo_app = lib.install(&fbneo_gzl_path).unwrap();
    local_assets::manual_bind(&lib, fbneo_id, "rom", &arcade_sf, &mounted).unwrap();
    let prep_sf = local_assets::prepare_launch(&lib, &fbneo_app, &mounted, false).unwrap();
    assert_eq!(prep_sf.effective_entry.as_deref(), Some("rom/sfiii3.zip"));
    let plan_sf = prep_sf.mount_plan.expect("arcade mount plan");
    assert_eq!(
        plan_sf.binds[0].target,
        std::path::PathBuf::from(local_assets::APP_VIEW_ROOT)
            .join(fbneo_id)
            .join("rom/sfiii3.zip")
    );

    // 4) Exact-match Store arcade package (`entry = "rom/kof98.zip"`) bound to renamed `拳皇98.7Z`:
    //    preserves explicit exact stem `kof98` while adapting extension to `.7z`.
    let kof_id = "io.gizlet.s.kof98";
    let kof_gzl = make_schema5_gzl(serde_json::json!({
        "schema": 5, "kind": "app", "id": kof_id, "name": "KOF 98",
        "platform": "fbneo", "version": "1.0.0", "runtime": 1,
        "target": apps::device_target(), "tier": "lite",
        "runner": "github.com/gizlet/runtime-fbneo",
        "args": ["--core", "fbneo"],
        "entry": "rom/kof98.zip",
        "assets": [
            { "name": "rom", "kind": "file", "mount": "rom/kof98.zip", "download": false, "required": true }
        ]
    }));
    let kof_gzl_path = tmp.0.join("kof98.gzl");
    fs::write(&kof_gzl_path, &kof_gzl).unwrap();
    let kof_app = lib.install(&kof_gzl_path).unwrap();
    local_assets::manual_bind(&lib, kof_id, "rom", &arcade_kof, &mounted).unwrap();
    let prep_kof = local_assets::prepare_launch(&lib, &kof_app, &mounted, false).unwrap();
    assert_eq!(prep_kof.effective_entry.as_deref(), Some("rom/kof98.7z"));

    // 5) Arcade app with a zipped non-ROM BIOS slot (`bios/boot.bin` expecting `.bin`) and a
    //    CHD-only entry slot (`detect: [".chd"]`) must still extract the single inner file from
    //    a manually bound `.zip`, while a `.zip`-mounted BIOS (`bios/neogeo.zip`) stays intact.
    let bios_zip = card.join("BIOS/boot.zip");
    fs::write(
        &bios_zip,
        make_raw_zip(&[(b"boot.bin", b"ARCADE_BIOS_DATA", 0x800, 0, 0o100644, None)]),
    )
    .unwrap();
    let neogeo_zip = card.join("BIOS/neogeo.zip");
    fs::write(
        &neogeo_zip,
        make_raw_zip(&[
            (b"sp-s2.sp1", b"NEOGEO_SP1", 0x800, 0, 0o100644, None),
            (b"sfix.sfix", b"NEOGEO_SFIX", 0x800, 0, 0o100644, None),
        ]),
    )
    .unwrap();
    let chd_zip = card.join("Roms/fbneo/game-chd.zip");
    fs::write(
        &chd_zip,
        make_raw_zip(&[(b"game.chd", b"MComprHD_INNER", 0x800, 0, 0o100644, None)]),
    )
    .unwrap();
    let arcade_bios_id = "io.gizlet.s.arcade-bios-zip";
    let arcade_bios_gzl = make_schema5_gzl(serde_json::json!({
        "schema": 5, "kind": "app", "id": arcade_bios_id, "name": "Arcade Zipped BIOS",
        "platform": "fbneo", "version": "1.0.0", "runtime": 1,
        "target": apps::device_target(), "tier": "lite",
        "runner": "github.com/gizlet/runtime-fbneo",
        "args": ["--core", "fbneo"],
        "entry": "rom/game.chd",
        "assets": [
            {
                "name": "rom", "kind": "file", "mount": "rom/game.chd",
                "download": false, "required": true,
                "detect": [{ "extensions": [".chd"] }]
            },
            {
                "name": "bios_detect", "kind": "file", "mount": "bios/boot.bin",
                "download": false, "required": false,
                "detect": [{ "extensions": [".bin"] }]
            },
            {
                "name": "bios_nodetect", "kind": "file", "mount": "bios/boot2.bin",
                "download": false, "required": false
            },
            {
                "name": "bios_zip", "kind": "file", "mount": "bios/neogeo.zip",
                "download": false, "required": false
            }
        ]
    }));
    let arcade_bios_gzl_path = tmp.0.join("arcade-bios-zip.gzl");
    fs::write(&arcade_bios_gzl_path, &arcade_bios_gzl).unwrap();
    lib.install(&arcade_bios_gzl_path).unwrap();

    let rom_bind = local_assets::manual_bind(&lib, arcade_bios_id, "rom", &chd_zip, &mounted).unwrap();
    assert_eq!(rom_bind.zip_entry.as_deref(), Some("game.chd"));
    let bios_detect_bind =
        local_assets::manual_bind(&lib, arcade_bios_id, "bios_detect", &bios_zip, &mounted).unwrap();
    assert_eq!(bios_detect_bind.zip_entry.as_deref(), Some("boot.bin"));
    let bios_nodetect_bind =
        local_assets::manual_bind(&lib, arcade_bios_id, "bios_nodetect", &bios_zip, &mounted).unwrap();
    assert_eq!(bios_nodetect_bind.zip_entry.as_deref(), Some("boot.bin"));
    let bios_zip_bind =
        local_assets::manual_bind(&lib, arcade_bios_id, "bios_zip", &neogeo_zip, &mounted).unwrap();
    assert_eq!(bios_zip_bind.zip_entry, None);

    // 6) Native binary app (`runner = None`, `entry = "bin/run"`, `mount = "rom.gba"`) bound to
    //    `custom.bin`: must NEVER rewrite non-runner slot mount paths.
    let native_id = "io.gizlet.native.extcheck";
    let native_gzl = make_schema5_gzl(serde_json::json!({
        "schema": 5, "kind": "app", "id": native_id, "name": "Native Ext",
        "version": "1.0.0", "runtime": 1,
        "target": apps::device_target(), "tier": "lite",
        "entry": "bin/run",
        "assets": [
            { "name": "rom", "kind": "file", "mount": "rom.gba", "download": false, "required": true }
        ]
    }));
    let native_gzl_path = tmp.0.join("native-ext.gzl");
    fs::write(&native_gzl_path, &native_gzl).unwrap();
    let native_app = lib.install(&native_gzl_path).unwrap();
    local_assets::manual_bind(&lib, native_id, "rom", &native_rom, &mounted).unwrap();
    let prep_native = local_assets::prepare_launch(&lib, &native_app, &mounted, false).unwrap();
    assert_eq!(prep_native.effective_entry, None);
    let plan_native = prep_native.mount_plan.expect("native mount plan");
    assert_eq!(plan_native.overlay_view_dir, None);
    assert_eq!(plan_native.binds[0].target, native_app.dir.join("rom.gba"));
}
