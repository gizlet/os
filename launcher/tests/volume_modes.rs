//! What the host proxy makes on a removable volume, apps may read, whatever umask the root side runs
//! with: the boot session's is 077. A test binary of its own, as it sets its process's umask.
#![cfg(unix)]

use gizlet_launcher::host_broker::{call, mock::Mock, Ctx, Volume};
use gizlet_launcher::permissions::{Mode, Permission};
use serde_json::json;
use std::fs;
use std::os::unix::fs::PermissionsExt;

#[test]
fn what_the_host_proxy_makes_on_a_volume_apps_may_read_under_the_sessions_umask() {
    let root = std::env::temp_dir().join(format!("gizlet-volume-modes-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let tf2 = root.join("tf2");
    fs::create_dir_all(tf2.join("roms/nes")).unwrap();
    fs::create_dir_all(root.join("home")).unwrap();
    fs::write(tf2.join("roms/nes/mario.nes"), b"NES\x1a rom").unwrap();
    fs::write(tf2.join("roms/run.sh"), b"#!/bin/sh\n").unwrap();
    fs::set_permissions(tf2.join("roms/run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    // As on the device: what root makes is its own alone unless it says otherwise.
    unsafe { libc::umask(0o077) };
    let backend = Mock::new(Vec::new(), vec![Volume { id: "tf2".into(), mount: tf2.clone() }], root.join("home"), root.join("saves"));
    let ctx = Ctx {
        app_id: "io.gizlet.files".into(),
        mode: Mode::App,
        kids: false,
        profile_id: "0123456789abcdef".into(),
        profile_dir: root.join("profile"),
        lang: "en".into(),
        effective: [Permission::FsExternal].into(),
        without_kids: Default::default(),
    };
    for (method, params) in [
        ("fs.external.mkdir", json!({ "volume": "tf2", "path": "backup" })),
        ("fs.external.copy", json!({ "volume": "tf2", "from": "roms", "to": "backup/roms" })),
        ("fs.external.copy", json!({ "volume": "tf2", "from": "roms/nes/mario.nes", "to": "mario.nes" })),
        ("fs.external.copy", json!({ "volume": "tf2", "from": "roms/run.sh", "to": "run.sh" })),
    ] {
        call(&ctx, &backend, method, &params).unwrap_or_else(|error| panic!("{method} {params}: {error:?}"));
    }
    let mode = |path: &str| fs::metadata(tf2.join(path)).unwrap().permissions().mode() & 0o7777;
    for (path, expected) in [
        ("backup", 0o755),
        ("backup/roms", 0o755),
        ("backup/roms/nes", 0o755),
        ("backup/roms/nes/mario.nes", 0o644),
        ("backup/roms/run.sh", 0o755),
        ("mario.nes", 0o644),
        ("run.sh", 0o755),
    ] {
        assert_eq!(mode(path), expected, "{path}: {:o}", mode(path));
    }
    let _ = fs::remove_dir_all(root);
}
