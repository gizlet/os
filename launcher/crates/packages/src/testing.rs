//! Packages for tests: what a `.gzl` holds, written without the tools that make real ones.

use crate::apps::{device_target, hex, Library, MANIFEST};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};

/// A minimal zip writer for the tests: stored entries with Unix modes.
pub fn zip(files: &[(&str, &[u8], u32)]) -> Vec<u8> {
    let (mut out, mut cd) = (Vec::new(), Vec::new());
    for (name, data, mode) in files {
        let offset = out.len() as u32;
        let crc = 0u32;
        let local = |v: &mut Vec<u8>, sig: u32| {
            v.extend_from_slice(&sig.to_le_bytes());
        };
        local(&mut out, 0x0403_4b50);
        out.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(data);
        local(&mut cd, 0x0201_4b50);
        cd.extend_from_slice(&(0x0314u16).to_le_bytes());
        cd.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        cd.extend_from_slice(&crc.to_le_bytes());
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

pub fn sum(data: &[u8]) -> String {
    hex(&Sha256::digest(data))
}

pub fn manifest(id: &str, target: &str) -> String {
    serde_json::json!({
        "schema": 1,
        "id": id,
        "name": "Hello",
        "names": {"zh-CN": "你好"},
        "version": "0.1.0",
        "description": null,
        "descriptions": {"zh-CN": "一个测试应用"},
        "color": "#7b4dff",
        "runtime": 1,
        "target": target,
        "tier": "lite",
        "entry": "bin/hello",
        "icon": "icon.png",
    }).to_string()
}

/// The test manifest with `schema` (left out when `None`) and `kind` (left out when `None`).
pub fn manifest_v(id: &str, schema: Option<u32>, kind: Option<&str>) -> String {
    let mut m: serde_json::Value = serde_json::from_str(&manifest(id, &device_target())).unwrap();
    let o = m.as_object_mut().unwrap();
    o.remove("schema");
    if let Some(schema) = schema {
        o.insert("schema".into(), schema.into());
    }
    if let Some(kind) = kind {
        o.insert("kind".into(), kind.into());
        // Every service provides a settings program; the test package's one executable serves.
        if kind == "service" {
            o.insert("settings".into(), "bin/hello".into());
        }
    }
    m.to_string()
}

pub fn package(dir: &Path, manifest: &str, extra: &[(&str, &[u8], u32)]) -> PathBuf {
    let exe: &[u8] = b"#!/bin/sh\necho hello\n";
    let mut files: Vec<(&str, &[u8], u32)> =
        vec![(MANIFEST, manifest.as_bytes(), 0o100644), ("bin/hello", exe, 0o100755)];
    files.extend_from_slice(extra);
    let sums: String = files.iter().map(|(n, d, _)| format!("{}  {n}\n", sum(d))).collect();
    files.push(("CHECKSUMS", sums.as_bytes(), 0o100644));
    let path = dir.join("hello.gzl");
    fs::write(&path, zip(&files)).unwrap();
    path
}

/// Hidden folders under apps/: staging, removals and backups.
pub fn leftovers(lib: &Library) -> usize {
    fs::read_dir(lib.apps_dir()).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with('.') && e.path().is_dir()).count()
}
