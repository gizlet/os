//! What the host proxy makes on a removable volume, apps may read, whatever umask the root side runs
//! with: the boot session's is 077. A test binary of its own, as it sets its process's umask.
#![cfg(unix)]

use gizlet_session::host_broker::{call, mock::Mock, Ctx, Volume};
use gizlet_packages::permissions::{Mode, Permission};
use serde_json::json;
use std::fs;
use std::os::unix::fs::PermissionsExt;

#[test]
fn what_the_host_proxy_makes_on_a_volume_apps_may_read_under_the_sessions_umask() {
    let root = std::env::temp_dir().join(format!("gizlet-volume-modes-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let tf2 = root.join("tf2");
    fs::create_dir_all(tf2.join("roms/nes")).unwrap();
    fs::write(tf2.join("roms/nes/mario.nes"), b"NES\x1a rom").unwrap();
    fs::write(tf2.join("roms/run.sh"), b"#!/bin/sh\n").unwrap();
    fs::set_permissions(tf2.join("roms/run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    let home = root.join("home");
    fs::create_dir_all(home.join("docs")).unwrap();
    fs::write(home.join("docs/run.sh"), b"#!/bin/sh\n").unwrap();
    fs::set_permissions(home.join("docs/run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(home.join("docs/readme.txt"), b"notes").unwrap();
    fs::set_permissions(home.join("docs/readme.txt"), fs::Permissions::from_mode(0o640)).unwrap();
    let usb = root.join("usb-sda1");
    fs::create_dir_all(usb.join("roms")).unwrap();
    fs::write(usb.join("roms/tool.sh"), b"#!/bin/sh\n").unwrap();
    fs::set_permissions(usb.join("roms/tool.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    let saves = root.join("saves");
    fs::create_dir_all(saves.join("io.gizlet.game")).unwrap();
    fs::write(saves.join("io.gizlet.game/slot1.sav"), b"save").unwrap();
    // As on the device: what root makes is its own alone unless it says otherwise.
    unsafe { libc::umask(0o077) };
    let backend = Mock::new(
        Vec::new(),
        vec![
            Volume::new("tf2", tf2.clone()),
            Volume::new("home", home.clone()),
            Volume::read_only("usb-sda1", usb.clone()),
        ],
        home.clone(),
        saves,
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
        effective: [Permission::FsExternal, Permission::SavesManage].into(),
        without_kids: Default::default(),
    };
    for (method, params) in [
        ("fs.external.mkdir", json!({ "volume": "tf2", "path": "backup" })),
        ("fs.external.copy", json!({ "volume": "tf2", "from": "roms", "to": "backup/roms" })),
        ("fs.external.copy", json!({ "volume": "tf2", "from": "roms/nes/mario.nes", "to": "mario.nes" })),
        ("fs.external.copy", json!({ "volume": "tf2", "from": "roms/run.sh", "to": "run.sh" })),
        ("fs.external.mkdir", json!({ "volume": "home", "path": "copied" })),
        ("fs.external.copy", json!({ "volume": "home", "from": "docs/run.sh", "to": "copied/run.sh" })),
        // Cross-volume: executable from tf2 into home strips +x (0640 / 0750).
        ("fs.external.copy", json!({ "volume": "tf2", "to_volume": "home", "from": "roms", "to": "from-tf2" })),
        ("fs.external.move", json!({ "volume": "tf2", "to_volume": "home", "from": "run.sh", "to": "moved-run.sh" })),
        // Cross-volume: home into tf2 becomes app-readable (0644 / 0755).
        ("fs.external.copy", json!({ "volume": "home", "to_volume": "tf2", "from": "docs", "to": "from-home" })),
        // Cross-volume: read-only USB into tf2 (0755) and into home (0640, non-executable).
        ("fs.external.copy", json!({ "volume": "usb-sda1", "to_volume": "tf2", "from": "roms", "to": "from-usb" })),
        ("fs.external.copy", json!({ "volume": "usb-sda1", "to_volume": "home", "from": "roms/tool.sh", "to": "usb-tool.sh" })),
        ("saves.export", json!({ "app_id": "io.gizlet.game", "dest_in_home": "Backups/game.zip" })),
    ] {
        call(&ctx, &backend, method, &params).unwrap_or_else(|error| panic!("{method} {params}: {error:?}"));
    }
    let mode = |path: &std::path::Path| fs::metadata(path).unwrap().permissions().mode() & 0o7777;
    for (path, expected) in [
        (tf2.join("backup"), 0o755),
        (tf2.join("backup/roms"), 0o755),
        (tf2.join("backup/roms/nes"), 0o755),
        (tf2.join("backup/roms/nes/mario.nes"), 0o644),
        (tf2.join("backup/roms/run.sh"), 0o755),
        (tf2.join("mario.nes"), 0o644),
        (tf2.join("from-home"), 0o755),
        (tf2.join("from-home/readme.txt"), 0o644),
        (tf2.join("from-home/run.sh"), 0o755),
        (tf2.join("from-usb"), 0o755),
        (tf2.join("from-usb/tool.sh"), 0o755),
        (home.join("copied"), 0o750),
        (home.join("copied/run.sh"), 0o640),
        (home.join("from-tf2"), 0o750),
        (home.join("from-tf2/nes"), 0o750),
        (home.join("from-tf2/nes/mario.nes"), 0o640),
        (home.join("from-tf2/run.sh"), 0o640),
        (home.join("moved-run.sh"), 0o640),
        (home.join("usb-tool.sh"), 0o640),
        (home.join("Backups"), 0o750),
        (home.join("Backups/game.zip"), 0o640),
    ] {
        assert_eq!(mode(&path), expected, "{}: {:o}", path.display(), mode(&path));
    }
    assert!(!tf2.join("run.sh").exists());
    let _ = fs::remove_dir_all(root);
}
