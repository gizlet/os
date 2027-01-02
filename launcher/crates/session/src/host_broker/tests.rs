use super::*;
use super::mock::Mock;
use crate::handoff::{LauncherMode, Paths};
use std::io::{BufRead, BufReader};
use std::sync::atomic::AtomicUsize;

const HALL: &str = "io.gizlet.arcade-hall";
const GAME: &str = "io.gizlet.overeaten";

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("gz-host-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn app(id: &str, kind: &str) -> Value {
    json!({ "id": id, "kind": kind, "name": id, "localized_name": id, "version": "1.0.0", "background": [] })
}

fn apps() -> Vec<Value> {
    vec![app(HALL, "app"), app(GAME, "app"), app("io.gizlet.live", "app"), app("io.gizlet.tailscale", "service")]
}

/// A context for the arcade hall running as `mode`, granted `granted` (in kids mode or not).
fn ctx(root: &Path, mode: Mode, kids: bool, granted: &[Permission]) -> Ctx {
    let granted: BTreeSet<Permission> = granted.iter().copied().collect();
    Ctx {
        app_id: HALL.into(),
        mode,
        args: Vec::new(),
        desktop_session: None,
        kids,
        profile_id: "0123456789abcdef".into(),
        profile_dir: root.join("profile"),
        lang: "en".into(),
        effective: permissions::effective(&Permission::ALL, &granted, mode, kids),
        without_kids: permissions::effective(&Permission::ALL, &granted, mode, false),
    }
}

/// A mock with a volume, a home and saves under `root`.
fn mock(root: &Path) -> Mock {
    for dir in ["tf2", "home", "profile/apps"] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    Mock::new(apps(), vec![Volume::new("tf2", root.join("tf2"))], root.join("home"), root.join("profile/apps"))
}

fn ok(result: Result<Value, Error>) -> Value {
    result.unwrap_or_else(|e| panic!("{e:?}"))
}

fn code_of(result: Result<Value, Error>) -> &'static str {
    result.expect_err("refused").code
}

#[test]
fn the_status_counts_internet_over_the_cable_as_the_launcher_does() {
    use gizlet_base::network::{Kind, Link};
    let link = |name: &str, kind, address: &str| Link { name: name.into(), kind, addresses: vec![address.parse().unwrap()], connection: 1 };
    let wifi = link("wlan0", Kind::Wifi, "192.168.1.20");
    let plain = link("usb0", Kind::Ethernet, "169.254.12.7");
    let dhcp = link("usb0", Kind::Ethernet, "192.168.2.3");
    let status = |links: &[Link], relay: bool| {
        let (main, kind, sharing) = super::device::network_status(links, relay);
        (main.map(|l| l.name.clone()), kind, sharing)
    };
    assert_eq!(status(&[wifi.clone(), plain.clone()], false), (Some("wlan0".into()), Some("wifi"), false), "a plain cable shares nothing");
    assert_eq!(status(std::slice::from_ref(&plain), false), (None, None, false), "offline with only the cable");
    assert_eq!(status(std::slice::from_ref(&plain), true), (None, Some("usb"), true), "Gizlet Desktop's relay");
    assert_eq!(status(std::slice::from_ref(&dhcp), false), (None, Some("usb"), true), "the computer's DHCP");
    assert_eq!(status(&[wifi, dhcp], false), (Some("wlan0".into()), Some("wifi"), true));
}

#[test]
fn a_launcher_gets_its_socket_with_every_permission_off_and_an_app_only_with_one() {
    let root = temp("listen");
    assert!(super::listens(&ctx(&root, Mode::Launcher, false, &[])), "hello and session.handoff, granted nothing");
    assert!(super::listens(&ctx(&root, Mode::Launcher, true, &[])));
    assert!(super::listens(&ctx(&root, Mode::Preview, false, &[])));
    assert!(!super::listens(&ctx(&root, Mode::App, false, &[])), "an app granted nothing has no socket");
    assert!(super::listens(&ctx(&root, Mode::App, false, &[Permission::AppsRead])));
    // Kids mode takes saves away: an app granted only that has nothing left there.
    assert!(!super::listens(&ctx(&root, Mode::App, true, &[Permission::SavesManage])));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn every_method_needs_its_permission_and_reads_its_params_strictly() {
    let root = temp("perm");
    let backend = mock(&root);
    let nothing = ctx(&root, Mode::Launcher, false, &[]);
    for (method, permission) in METHODS {
        let error = call(&nothing, &backend, method, &json!({})).expect_err(method);
        assert_eq!((error.code, error.permission), (code::PERMISSION_DENIED, Some(permission.id())), "{method}");
    }
    let all = ctx(&root, Mode::Launcher, false, &Permission::ALL);
    assert_eq!(code_of(call(&all, &backend, "apps.list", &json!({ "include_all": true }))), code::INVALID_PARAMS, "unknown keys are not ignored");
    assert_eq!(code_of(call(&all, &backend, "apps.list", &json!([1]))), code::INVALID_PARAMS);
    assert_eq!(code_of(call(&all, &backend, "apps.delete", &json!({}))), code::INVALID_PARAMS);
    assert_eq!(code_of(call(&all, &backend, "device.set_brightness", &json!({ "percent": 2 }))), code::INVALID_PARAMS, "never darker than 5%");
    assert_eq!(code_of(call(&all, &backend, "device.set_volume", &json!({ "percent": 101 }))), code::INVALID_PARAMS);
    assert_eq!(code_of(call(&all, &backend, "media.command", &json!({ "id": "io.gizlet.live", "command": "seek" }))), code::INVALID_PARAMS);
    assert_eq!(ok(call(&all, &backend, "device.set_brightness", &json!({ "percent": 80 }))), json!({ "percent": 80 }));
    // A request line: id echoed, unknown fields refused.
    let answer = answer(&all, &backend, r#"{"id":7,"method":"power.sleep","params":{}}"#);
    assert_eq!(answer, json!({ "id": 7, "ok": true, "result": {} }));
    let answer = super::answer(&all, &backend, r#"{"id":"a","method":"power.sleep","extra":1}"#);
    assert_eq!(answer["error"]["code"], "invalid_params");
    assert_eq!(super::answer(&all, &backend, "not json")["error"]["code"], "invalid_params");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn the_app_library_hides_itself_and_services_unless_asked() {
    let root = temp("apps");
    let backend = mock(&root);
    let reader = ctx(&root, Mode::Launcher, false, &[Permission::AppsRead]);
    let ids = |v: Value| v["apps"].as_array().unwrap().iter().map(|a| a["id"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert_eq!(ids(ok(call(&reader, &backend, "apps.list", &Value::Null))), [GAME, "io.gizlet.live"]);
    let everything = ok(call(&reader, &backend, "apps.list", &json!({ "include_services": true, "include_self": true })));
    assert_eq!(ids(everything.clone()).len(), 4);
    assert!(everything["apps"].as_array().unwrap().iter().any(|a| a["id"] == HALL && a["is_self"] == true));
    assert_eq!(ok(call(&reader, &backend, "apps.get", &json!({ "id": GAME })))["app"]["id"], GAME);
    assert_eq!(code_of(call(&reader, &backend, "apps.get", &json!({ "id": "io.gizlet.gone" }))), code::NOT_FOUND);
    assert_eq!(code_of(call(&reader, &backend, "apps.get", &json!({ "id": "../etc" }))), code::INVALID_PARAMS);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn installed_apps_report_their_runner_and_entry_extension_without_the_path() {
    let root = temp("runner");
    let library = gizlet_packages::apps::Library::new(root.clone());
    let paths = Paths::under(&root.join("run"));
    let backend = device::Device::new(root.clone(), paths.clone());
    let launcher = ctx(&root, Mode::Launcher, false, &[Permission::AppsRead, Permission::AppsLaunch]);
    let games = [
        ("dev.example.mono", "io.gizlet.runtime-rag", "private/game.gb", "gb"),
        ("dev.example.color", "github.com/gizlet/runtime-rag", "private/game.v2.GbC", "gbc"),
    ];
    for (id, runner, entry, _) in games {
        let dir = library.apps_dir().join(id);
        fs::create_dir_all(&dir).unwrap();
        let manifest = json!({
            "schema": 3, "kind": "app", "id": id, "name": id, "version": "1.0.0",
            "target": gizlet_packages::apps::device_target(), "tier": "lite", "platform": "gb",
            "runner": runner, "entry": entry, "args": ["--private-option"]
        });
        fs::write(dir.join(gizlet_packages::apps::MANIFEST), manifest.to_string()).unwrap();
    }
    let listed = ok(call(&launcher, &backend, "apps.list", &json!({})));
    for (id, runner, _, extension) in games {
        let listed = listed["apps"].as_array().unwrap().iter().find(|a| a["id"] == id).unwrap();
        let detail = ok(call(&launcher, &backend, "apps.get", &json!({ "id": id })));
        for app in [listed, &detail["app"]] {
            assert_eq!(app["runner"], runner);
            assert_eq!(app["entry_extension"], extension);
            assert!(app.get("playability").is_none(), "no required slots");
            assert!(!app.to_string().contains("private"));
        }
    }
    let id = games[1].0;
    let params = json!({ "id": id, "args": ["--mode=hd2d-dynamic"] });
    assert_eq!(ok(call(&launcher, &backend, "apps.launch", &params))["handoff"], "exit_to_run");
    assert_eq!(paths.read_state().next, Some(Target::App { id: id.into(), args: vec!["--mode=hd2d-dynamic".into()] }));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn required_rom_status_is_current_at_launch_and_keeps_the_binding_private() {
    use gizlet_packages::local_assets::{self, MountedVolumes, VolumeInfo};

    let root = temp("rom");
    let library = gizlet_packages::apps::Library::new(root.clone());
    let paths = Paths::under(&root.join("run"));
    let backend = device::Device::new(root.clone(), paths.clone());
    let reader = ctx(&root, Mode::Launcher, false, &[Permission::AppsRead]);
    let launcher = ctx(&root, Mode::Launcher, false, &[Permission::AppsLaunch]);
    let id = "dev.example.rom";
    let optional = "dev.example.optional";
    for (id, required) in [(id, true), (optional, false)] {
        let dir = library.apps_dir().join(id);
        fs::create_dir_all(&dir).unwrap();
        let manifest = json!({
            "schema": 5, "kind": "app", "id": id, "name": id, "version": "1.0.0",
            "target": gizlet_packages::apps::device_target(), "tier": "lite", "platform": "gb",
            "runner": "github.com/gizlet/runtime-rag", "entry": if required { "private/game.gb" } else { "bundled.gb" },
            "assets": [{ "name": "private-rom", "title": "private title", "kind": "file",
                         "mount": "private/game.gb", "download": false, "required": required }]
        });
        fs::write(dir.join(gizlet_packages::apps::MANIFEST), manifest.to_string()).unwrap();
        if !required {
            fs::write(dir.join("bundled.gb"), b"game").unwrap();
        }
    }
    let params = json!({ "id": id });
    let check = |expected: &str| {
        let listed = ok(call(&reader, &backend, "apps.list", &json!({})));
        for game in [id, optional] {
            let row = listed["apps"].as_array().unwrap().iter().find(|app| app["id"] == game).unwrap();
            let detail = ok(call(&reader, &backend, "apps.get", &json!({ "id": game })));
            for app in [row, &detail["app"]] {
                if game == id {
                    assert_eq!(app["playability"], expected);
                } else {
                    assert!(app.get("playability").is_none());
                }
                assert!(!app.to_string().contains("private"));
            }
        }
    };
    let refused = |code| {
        let err = call(&launcher, &backend, "apps.launch", &params).unwrap_err();
        assert_eq!(err.code, code);
        assert!(!err.message.contains("private"));
        assert_eq!(paths.read_state().next, None);
    };
    check("missing");
    refused("assets_missing");
    let card = root.canonicalize().unwrap().join("private-card");
    let rom = card.join("private.gb");
    fs::create_dir(&card).unwrap();
    fs::write(&rom, b"game").unwrap();
    let mounted = MountedVolumes::from_volumes(vec![VolumeInfo {
        key: format!("path:{}", card.display()), label: "private label".into(), mount_root: card.clone(),
    }]);
    local_assets::manual_bind(&library, id, "private-rom", &rom, &mounted).unwrap();
    check("ready");
    fs::remove_file(&rom).unwrap(); // The list just shown is now stale.
    refused("assets_missing");
    fs::remove_dir(&card).unwrap();
    check("offline");
    refused("assets_offline");
    fs::create_dir(&card).unwrap();
    fs::write(&rom, b"game").unwrap();
    for game in [id, optional] {
        assert_eq!(ok(call(&launcher, &backend, "apps.launch", &json!({ "id": game })))["handoff"], "exit_to_run");
        assert_eq!(paths.take_state().next, Some(Target::App { id: game.into(), args: vec![] }));
    }
    let _ = fs::remove_dir_all(root);
}

#[test]
fn unavailable_games_still_require_permission_and_parental_approval() {
    let root = temp("rom-perms");
    let mut game = app(GAME, "app");
    game["playability"] = "missing".into();
    let backend = Mock::new(vec![game], vec![], root.join("home"), root.join("saves")).kids_allowing(&[]);
    let params = json!({ "id": GAME });
    let reader = ctx(&root, Mode::Launcher, false, &[Permission::AppsRead]);
    let launcher = ctx(&root, Mode::Launcher, false, &[Permission::AppsLaunch]);
    let kid = ctx(&root, Mode::Launcher, true, &Permission::ALL);
    assert_eq!(code_of(call(&reader, &backend, "apps.launch", &params)), code::PERMISSION_DENIED);
    assert_eq!(code_of(call(&launcher, &backend, "apps.get", &params)), code::PERMISSION_DENIED);
    assert_eq!(code_of(call(&launcher, &backend, "apps.launch", &params)), code::ASSETS_MISSING);
    assert_eq!(ok(call(&kid, &backend, "apps.list", &json!({})))["apps"], json!([]));
    assert_eq!(code_of(call(&kid, &backend, "apps.get", &params)), code::NOT_FOUND);
    assert_eq!(code_of(call(&kid, &backend, "apps.launch", &params)), code::KIDS_MODE_BLOCKED);
    assert!(backend.handoffs().is_empty());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn pending_archives_have_no_entry_metadata() {
    let root = temp("pending");
    let library = gizlet_packages::apps::Library::new(root.clone());
    let dir = library.apps_dir().join(GAME);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(gizlet_packages::apps::MANIFEST), gizlet_packages::testing::manifest_v(GAME, Some(3), Some("app"))).unwrap();
    let mut app = library.load(&dir).unwrap();
    assert_eq!(device::entry_metadata(&app), (None, None));
    app.manifest.runner = Some("io.gizlet.runtime-rag".into());
    app.manifest.entry = "folder.with.dots/game.".into();
    assert_eq!(device::entry_metadata(&app), (Some("io.gizlet.runtime-rag"), None));
    app.manifest.entry = "folder.with.dots/game.ZIP".into();
    assert_eq!(device::entry_metadata(&app), (Some("io.gizlet.runtime-rag"), Some("zip".into())));
    app.pending_gzl = Some(root.join("game.gzl"));
    assert_eq!(device::entry_metadata(&app), (None, None));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn launching_hands_the_screen_over_flat_and_comes_back() {
    let root = temp("launch");
    let backend = mock(&root);
    let launcher = ctx(&root, Mode::Launcher, false, &[Permission::AppsLaunch, Permission::SystemOpen]);
    assert_eq!(ok(call(&launcher, &backend, "apps.launch", &json!({ "id": GAME, "args": ["--level", "2"] }))), json!({ "handoff": "exit_to_run" }));
    assert_eq!(code_of(call(&launcher, &backend, "apps.launch", &json!({ "id": HALL }))), code::INVALID_PARAMS, "not itself");
    assert_eq!(code_of(call(&launcher, &backend, "apps.launch", &json!({ "id": "io.gizlet.gone" }))), code::NOT_FOUND);
    assert_eq!(ok(call(&launcher, &backend, "system.open", &json!({ "target": "settings/wifi" }))), json!({ "handoff": "exit_to_system" }));
    assert_eq!(code_of(call(&launcher, &backend, "system.open", &json!({ "target": "settings/root" }))), code::INVALID_PARAMS);
    assert_eq!(ok(call(&launcher, &backend, "apps.resume", &json!({ "id": "io.gizlet.live" }))), json!({ "handoff": "exit_to_resume" }));
    assert_eq!(code_of(call(&launcher, &backend, "apps.resume", &json!({ "id": GAME }))), code::NOT_FOUND, "only what plays in the background");
    let back = Some(Target::Launcher { id: HALL.into(), mode: LauncherMode::Launcher });
    assert_eq!(
        backend.handoffs(),
        [
            (Target::App { id: GAME.into(), args: vec!["--level".into(), "2".into()] }, back.clone()),
            (Target::System { target: "settings/wifi".into() }, back.clone()),
            (Target::App { id: "io.gizlet.live".into(), args: vec![] }, back),
        ]
    );
    // Launchers cannot pass return: false (they use system.open("home")).
    assert_eq!(code_of(call(&launcher, &backend, "apps.launch", &json!({ "id": GAME, "return": false }))), code::INVALID_PARAMS);
    assert_eq!(code_of(call(&launcher, &backend, "apps.resume", &json!({ "id": "io.gizlet.live", "return": false }))), code::INVALID_PARAMS);
    assert_eq!(code_of(call(&launcher, &backend, "system.open", &json!({ "target": "settings/wifi", "return": false }))), code::INVALID_PARAMS);
    assert_eq!(code_of(call(&launcher, &backend, "apps.launch", &json!({ "id": GAME, "return": "no" }))), code::INVALID_PARAMS);

    // An ordinary app pushes itself onto the return stack by default (preserving launch args),
    // and can pass return: false to replace its layer without pushing.
    let app_ctx = Ctx { mode: Mode::App, args: vec!["--pane=left".into()], ..launcher.clone() };
    let app_self = Some(Target::App { id: HALL.into(), args: vec!["--pane=left".into()] });
    ok(call(&app_ctx, &backend, "apps.launch", &json!({ "id": GAME })));
    assert_eq!(backend.handoffs().last().unwrap().1, app_self);
    ok(call(&app_ctx, &backend, "apps.launch", &json!({ "id": GAME, "return": false })));
    assert_eq!(backend.handoffs().last().unwrap().1, None);
    ok(call(&app_ctx, &backend, "apps.resume", &json!({ "id": "io.gizlet.live" })));
    assert_eq!(backend.handoffs().last().unwrap().1, app_self);
    ok(call(&app_ctx, &backend, "apps.resume", &json!({ "id": "io.gizlet.live", "return": false })));
    assert_eq!(backend.handoffs().last().unwrap().1, None);
    ok(call(&app_ctx, &backend, "system.open", &json!({ "target": "settings/wifi" })));
    assert_eq!(backend.handoffs().last().unwrap().1, app_self);
    ok(call(&app_ctx, &backend, "system.open", &json!({ "target": "settings/wifi", "return": false })));
    assert_eq!(backend.handoffs().last().unwrap().1, None);
    // system.open("home") never pushes a return target regardless of return flag.
    ok(call(&app_ctx, &backend, "system.open", &json!({ "target": "home" })));
    assert_eq!(backend.handoffs().last().unwrap().1, None);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn ordinary_app_receives_return_context_in_hello_when_authorized() {
    let root = temp("app-return-ctx");
    let run = root.join("run");
    fs::create_dir_all(&run).unwrap();
    let paths = Paths::under(&run);
    let ret = ReturnContext {
        reason: "app_exit".into(),
        app_id: Some(GAME.into()),
        duration_secs: 42,
        exit_code: Some(0),
        backgrounded: false,
    };
    paths
        .write_state(&crate::handoff::State { return_context: Some(ret.clone()), ..Default::default() })
        .unwrap();
    let backend = mock(&root).handing_off_in(paths);

    for perm in [Permission::AppsRead, Permission::AppsLaunch] {
        let app = ctx(&root, Mode::App, false, &[perm]);
        let h = hello(&app, &backend);
        assert_eq!(h["return_context"]["app_id"], GAME, "{perm:?} receives return_context");
        assert_eq!(h["return_context"]["duration_secs"], 42);
    }
    let fs_only = ctx(&root, Mode::App, false, &[Permission::FsExternal]);
    assert_eq!(hello(&fs_only, &backend)["return_context"], Value::Null);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn kids_mode_keeps_to_the_whitelist_and_the_safe_pages() {
    let root = temp("kids");
    let backend = mock(&root).kids_allowing(&[GAME]);
    let kid = ctx(&root, Mode::Launcher, true, &Permission::ALL);
    assert_eq!(kid.capabilities(), ["apps.read", "apps.launch", "status.read", "system.open", "device.control"]);
    let listed = ok(call(&kid, &backend, "apps.list", &json!({ "include_services": true })));
    assert_eq!(listed["apps"].as_array().unwrap().len(), 1, "only what a parent allowed");
    assert_eq!(code_of(call(&kid, &backend, "apps.get", &json!({ "id": "io.gizlet.live" }))), code::NOT_FOUND);
    ok(call(&kid, &backend, "apps.launch", &json!({ "id": GAME })));
    assert_eq!(code_of(call(&kid, &backend, "apps.launch", &json!({ "id": "io.gizlet.live" }))), code::KIDS_MODE_BLOCKED);
    assert_eq!(code_of(call(&kid, &backend, "system.open", &json!({ "target": "store" }))), code::KIDS_MODE_BLOCKED);
    assert_eq!(code_of(call(&kid, &backend, "system.open", &json!({ "target": "settings/wifi" }))), code::KIDS_MODE_BLOCKED);
    ok(call(&kid, &backend, "system.open", &json!({ "target": "power" })));
    assert_eq!(ok(call(&kid, &backend, "status.get", &json!({})))["now_playing"], Value::Null, "no Now Playing for a child");
    ok(call(&kid, &backend, "device.set_volume", &json!({ "percent": 30 })));
    ok(call(&kid, &backend, "power.sleep", &json!({})));
    assert_eq!(code_of(call(&kid, &backend, "media.command", &json!({ "id": "io.gizlet.live", "command": "next" }))), code::KIDS_MODE_BLOCKED);
    assert_eq!(code_of(call(&kid, &backend, "downloads.cancel", &json!({ "id": GAME }))), code::KIDS_MODE_BLOCKED);
    for method in ["fs.external.volumes", "saves.list", "packages.storage"] {
        assert_eq!(code_of(call(&kid, &backend, method, &json!({}))), code::KIDS_MODE_BLOCKED, "{method}");
    }
    let _ = fs::remove_dir_all(root);
}

#[test]
fn a_launcher_tried_out_only_reads() {
    let root = temp("preview");
    let backend = mock(&root);
    let preview = ctx(&root, Mode::Preview, false, &Permission::ALL);
    assert_eq!(preview.capabilities(), ["apps.read", "status.read"]);
    ok(call(&preview, &backend, "apps.list", &json!({})));
    assert!(ok(call(&preview, &backend, "status.get", &json!({})))["battery"]["percent"].is_u64());
    assert_eq!(code_of(call(&preview, &backend, "apps.launch", &json!({ "id": GAME }))), code::PERMISSION_DENIED);
    assert_eq!(code_of(call(&preview, &backend, "device.set_volume", &json!({ "percent": 5 }))), code::PERMISSION_DENIED);
    let hello = hello(&preview, &backend);
    assert_eq!((hello["type"].as_str(), hello["version"].as_u64(), hello["mode"].as_str()), (Some("hello"), Some(1), Some("preview")));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn device_exposes_only_the_current_home_to_authorized_file_managers() {
    let root = temp("home-volume");
    let device = device::Device::new(root.clone(), Paths::under(&root.join("run")));
    let home = gizlet_base::profiles::Profiles::new(root.clone()).current_dir().unwrap().join("home");
    let request = json!({ "volume": "home", "path": "Music" });
    let manager = ctx(&root, Mode::App, false, &[Permission::FsExternal]);
    let volumes = ok(call(&manager, &device, "fs.external.volumes", &Value::Null));
    let homes: Vec<_> = volumes["volumes"].as_array().unwrap().iter().filter(|v| v["id"] == "home").collect();
    assert_eq!(homes.len(), 1);
    assert_eq!(homes[0]["mount"], json!(home));
    for (caller, code) in [
        (ctx(&root, Mode::App, false, &[]), code::PERMISSION_DENIED),
        (ctx(&root, Mode::Preview, false, &[Permission::FsExternal]), code::PERMISSION_DENIED),
        (ctx(&root, Mode::App, true, &[Permission::FsExternal]), code::KIDS_MODE_BLOCKED),
    ] {
        assert_eq!(code_of(call(&caller, &device, "fs.external.mkdir", &request)), code);
        assert!(!home.join("Music").exists());
    }
    ok(call(&manager, &device, "fs.external.mkdir", &request));
    assert!(home.join("Music").is_dir());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn files_on_a_volume_stay_on_it() {
    let root = temp("files");
    let backend = mock(&root);
    let files = ctx(&root, Mode::App, false, &[Permission::FsExternal]);
    let tf2 = root.join("tf2");
    fs::create_dir_all(tf2.join("inbox")).unwrap();
    fs::write(tf2.join("inbox/mario.nes"), b"NES\x1a rom").unwrap();
    fs::write(root.join("secret"), b"root's").unwrap();
    std::os::unix::fs::symlink(root.join("secret"), tf2.join("inbox/link")).unwrap();
    std::os::unix::fs::symlink(&root, tf2.join("escape")).unwrap();
    let volumes = ok(call(&files, &backend, "fs.external.volumes", &json!({})));
    assert_eq!(volumes["volumes"][0]["id"], "tf2");
    let listed = ok(call(&files, &backend, "fs.external.ls", &json!({ "volume": "tf2", "path": "inbox" })));
    let kinds: Vec<(String, String)> = listed["entries"].as_array().unwrap().iter().map(|e| (e["name"].as_str().unwrap().into(), e["kind"].as_str().unwrap().into())).collect();
    assert_eq!(kinds, [("link".to_string(), "link".to_string()), ("mario.nes".into(), "file".into())], "a link is shown as one, not followed");
    for bad in ["../secret", "/inbox", "inbox/../..", "escape", "escape/secret", "inbox/link/x"] {
        let error = call(&files, &backend, "fs.external.ls", &json!({ "volume": "tf2", "path": bad })).expect_err(bad);
        assert!(matches!(error.code, code::INVALID_PARAMS | code::NOT_FOUND), "{bad}: {error:?}");
    }
    assert_eq!(code_of(call(&files, &backend, "fs.external.ls", &json!({ "volume": "usb9", "path": "" }))), code::NOT_FOUND);
    ok(call(&files, &backend, "fs.external.mkdir", &json!({ "volume": "tf2", "path": "games" })));
    ok(call(&files, &backend, "fs.external.mkdir", &json!({ "volume": "tf2", "path": "games/nes" })));
    ok(call(&files, &backend, "fs.external.copy", &json!({ "volume": "tf2", "from": "inbox/mario.nes", "to": "games/nes/copy.nes" })));
    assert_eq!(fs::read(tf2.join("games/nes/copy.nes")).unwrap(), b"NES\x1a rom");
    ok(call(&files, &backend, "fs.external.move", &json!({ "volume": "tf2", "from": "inbox/mario.nes", "to": "games/nes/mario.nes" })));
    assert!(tf2.join("games/nes/mario.nes").is_file() && !tf2.join("inbox/mario.nes").exists());
    assert_eq!(code_of(call(&files, &backend, "fs.external.move", &json!({ "volume": "tf2", "from": "games/nes/copy.nes", "to": "games/nes/mario.nes" }))), code::INVALID_PARAMS, "no overwriting unasked");
    // A program stays one, copied alone or in a folder.
    {
        use std::os::unix::fs::PermissionsExt;
        fs::write(tf2.join("games/run.sh"), b"#!/bin/sh\n").unwrap();
        fs::set_permissions(tf2.join("games/run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
        ok(call(&files, &backend, "fs.external.copy", &json!({ "volume": "tf2", "from": "games/run.sh", "to": "games/again.sh" })));
    }
    ok(call(&files, &backend, "fs.external.copy", &json!({ "volume": "tf2", "from": "games", "to": "backup" })));
    assert!(tf2.join("backup/nes/mario.nes").is_file());
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &str| fs::metadata(tf2.join(path)).unwrap().permissions().mode();
        for program in ["games/again.sh", "backup/run.sh", "backup/again.sh"] {
            assert_eq!(mode(program) & 0o100, 0o100, "{program} is executable: {:o}", mode(program));
        }
        assert_eq!(mode("backup/nes/mario.nes") & 0o111, 0, "and the rest is not");
    }
    let stat = ok(call(&files, &backend, "fs.external.stat", &json!({ "volume": "tf2", "path": "backup/nes/mario.nes" })));
    assert_eq!((stat["entry"]["kind"].as_str(), stat["entry"]["size"].as_u64()), (Some("file"), Some(8)));
    assert_eq!(code_of(call(&files, &backend, "fs.external.rm", &json!({ "volume": "tf2", "path": "backup" }))), code::INVALID_PARAMS, "a full folder needs recursive");
    ok(call(&files, &backend, "fs.external.rm", &json!({ "volume": "tf2", "path": "backup", "recursive": true })));
    ok(call(&files, &backend, "fs.external.rm", &json!({ "volume": "tf2", "path": "inbox/link" })));
    assert!(root.join("secret").exists(), "removing a link never touches what it points to");
    assert_eq!(code_of(call(&files, &backend, "fs.external.rm", &json!({ "volume": "tf2", "path": "" }))), code::INVALID_PARAMS);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn a_backup_holds_no_more_than_a_restore_takes() {
    let root = temp("backup-limits");
    let saves = root.join("profile/apps").join(GAME);
    fs::create_dir_all(saves.join("slots")).unwrap();
    fs::write(saves.join("slots/1.sav"), b"12345").unwrap();
    fs::write(saves.join("config.ini"), b"level = 3\n").unwrap();
    let backend = mock(&root);
    let manager = ctx(&root, Mode::App, false, &[Permission::SavesManage]);
    let export = |name: &str| call(&manager, &backend, "saves.export", &json!({ "app_id": GAME, "dest_in_home": name }));
    // A folder and two files, 15 bytes: as much as a restore takes, there and back.
    let _limits = super::files::limit_backups(3, 15);
    ok(export("at.zip"));
    let restored = ok(call(&manager, &backend, "saves.import", &json!({ "app_id": GAME, "src_in_home": "at.zip" })));
    assert_eq!(restored, json!({ "restored_files": 2, "bytes": 15 }));
    // A byte more, or a file more: no backup, and nothing partial left in the home.
    fs::write(saves.join("config.ini"), b"level = 33\n").unwrap();
    assert_eq!(code_of(export("bytes.zip")), code::TOO_LARGE);
    fs::write(saves.join("config.ini"), b"level = 3\n").unwrap();
    fs::write(saves.join("slots/2.sav"), b"").unwrap();
    assert_eq!(code_of(export("entries.zip")), code::TOO_LARGE);
    let home: Vec<String> = fs::read_dir(root.join("home")).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert_eq!(home, ["at.zip"]);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn a_backup_holds_everything_or_fails() {
    let root = temp("deep-saves");
    let saves = root.join("profile/apps").join(GAME);
    let mut deep = saves.clone();
    for level in 0..70 {
        deep = deep.join(format!("d{level}"));
    }
    fs::create_dir_all(&deep).unwrap();
    fs::write(deep.join("far.sav"), b"far").unwrap();
    let backend = mock(&root);
    let manager = ctx(&root, Mode::App, false, &[Permission::SavesManage]);
    let error = call(&manager, &backend, "saves.export", &json!({ "app_id": GAME, "dest_in_home": "deep.zip" })).unwrap_err();
    assert!(error.message.contains("nested more than 64 deep"), "{error:?}");
    let home: Vec<_> = fs::read_dir(root.join("home")).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert!(home.is_empty(), "no backup, and nothing partial left: {home:?}");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn a_folder_copy_keeps_names_that_are_not_utf8() {
    use std::os::unix::ffi::OsStrExt;
    let root = temp("bytes");
    let backend = mock(&root);
    let files = ctx(&root, Mode::App, false, &[Permission::FsExternal]);
    let tf2 = root.join("tf2");
    fs::create_dir_all(tf2.join("saves/sub")).unwrap();
    // Latin-1 "café.sav", as an old card or a Windows tool may have written it.
    let odd = std::ffi::OsStr::from_bytes(b"caf\xe9.sav");
    if let Err(error) = fs::write(tf2.join("saves/sub").join(odd), b"progress") {
        // APFS, on a Mac, takes UTF-8 names only; the card's filesystems take any.
        eprintln!("skipped: this filesystem refuses the name ({error})");
        let _ = fs::remove_dir_all(root);
        return;
    }
    fs::write(tf2.join("saves/plain.sav"), b"plain").unwrap();
    ok(call(&files, &backend, "fs.external.copy", &json!({ "volume": "tf2", "from": "saves", "to": "copy" })));
    assert_eq!(fs::read(tf2.join("copy/sub").join(odd)).unwrap(), b"progress", "nothing left behind");
    assert_eq!(fs::read(tf2.join("copy/plain.sav")).unwrap(), b"plain");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn a_backup_keeps_what_runs_runnable() {
    use std::os::unix::fs::PermissionsExt;
    let root = temp("runnable");
    let backend = mock(&root);
    let manager = ctx(&root, Mode::App, false, &[Permission::SavesManage]);
    let saves = root.join("profile/apps").join(GAME);
    fs::create_dir_all(saves.join("bin")).unwrap();
    fs::write(saves.join("bin/run.sh"), b"#!/bin/sh\n").unwrap();
    fs::set_permissions(saves.join("bin/run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(saves.join("slot.sav"), b"progress").unwrap();
    ok(call(&manager, &backend, "saves.export", &json!({ "app_id": GAME, "dest_in_home": "Backups/runnable.zip" })));
    fs::remove_dir_all(&saves).unwrap();
    fs::create_dir_all(&saves).unwrap();
    ok(call(&manager, &backend, "saves.import", &json!({ "app_id": GAME, "src_in_home": "Backups/runnable.zip" })));
    let mode = |name: &str| fs::metadata(saves.join(name)).unwrap().permissions().mode();
    assert_ne!(mode("bin/run.sh") & 0o100, 0, "still runs: {:o}", mode("bin/run.sh"));
    assert_eq!(mode("slot.sav") & 0o111, 0);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn only_its_own_folder_of_sockets_is_made_roots() {
    assert!(super::fixes_dir(Path::new(super::DIR), false));
    assert!(super::fixes_dir(Path::new("/tmp/gizlet-host-mock"), true), "one made for the socket");
    assert!(!super::fixes_dir(Path::new("/tmp"), false), "one that was there keeps its mode");
}

#[test]
fn a_client_that_stops_reading_is_dropped_and_one_that_leaves_is_let_go() {
    let root = temp("stalled");
    let uid = unsafe { libc::getuid() };
    fs::create_dir_all(root.join("run")).unwrap();
    let paths = Paths::under(&root.join("run"));
    let launcher = ctx(&root, Mode::Launcher, false, &[Permission::AppsRead]);
    let broker = HostBroker::start_in(&root.join("host"), launcher, Arc::new(mock(&root)), uid, paths, Box::new(|| {})).unwrap();
    let path = broker.path().unwrap().to_path_buf();
    let shared = broker.shared.clone();
    let kept = |n: usize| {
        let until = Instant::now() + Duration::from_secs(5);
        while shared.clients.lock().unwrap().len() != n && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        shared.clients.lock().unwrap().len() == n
    };
    // Connected, never reading: its buffer fills, and the next write gives up.
    let stalled = UnixStream::connect(&path).unwrap();
    assert!(kept(1));
    let big = json!({ "pad": "x".repeat(64 << 10) });
    let started = Instant::now();
    for _ in 0..256 {
        shared.broadcast("status.changed", big.clone());
        if !shared.has_clients() {
            break;
        }
    }
    assert!(!shared.has_clients(), "dropped once it stopped taking lines");
    assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
    assert!(kept(0));
    drop(stalled);
    // Many that read their hello and leave, with no event between: none is kept.
    for _ in 0..50 {
        let stream = UnixStream::connect(&path).unwrap();
        let mut hello = String::new();
        BufReader::new(&stream).read_line(&mut hello).unwrap();
        assert!(hello.contains("\"hello\""), "{hello}");
    }
    assert!(kept(0), "{} kept", shared.clients.lock().unwrap().len());
    drop(broker);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn an_overwrite_keeps_what_it_replaces_until_it_is_done() {
    use std::os::unix::fs::PermissionsExt;
    let root = temp("overwrite");
    let backend = mock(&root);
    let files = ctx(&root, Mode::App, false, &[Permission::FsExternal]);
    let tf2 = root.join("tf2");
    fs::create_dir_all(tf2.join("roms/nes")).unwrap();
    fs::write(tf2.join("roms/nes/mario.nes"), b"new rom").unwrap();
    fs::write(tf2.join("old.nes"), b"old rom").unwrap();
    let copy = |from: &str, to: &str| call(&files, &backend, "fs.external.copy", &json!({ "volume": "tf2", "from": from, "to": to, "overwrite": true }));
    let left = |dir: &str| -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(tf2.join(dir)).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        names
    };
    // A file over a file, and a folder over a file: each replaced, nothing of the work left beside it.
    ok(copy("roms/nes/mario.nes", "old.nes"));
    assert_eq!(fs::read(tf2.join("old.nes")).unwrap(), b"new rom");
    ok(copy("roms/nes", "old.nes"));
    assert!(tf2.join("old.nes/mario.nes").is_file());
    assert_eq!(left(""), ["old.nes", "roms"]);
    // Never onto what holds the source, which would delete it, nor into itself.
    for (from, to) in [("roms/nes/mario.nes", "roms"), ("roms/nes/mario.nes", "roms/nes"), ("roms", "roms/nes/copy")] {
        assert_eq!(code_of(copy(from, to)), code::INVALID_PARAMS, "{from} → {to}");
        assert_eq!(code_of(call(&files, &backend, "fs.external.move", &json!({ "volume": "tf2", "from": from, "to": to, "overwrite": true }))), code::INVALID_PARAMS, "{from} ⇢ {to}");
    }
    assert_eq!(fs::read(tf2.join("roms/nes/mario.nes")).unwrap(), b"new rom");
    // A copy that fails part way leaves the destination as it was.
    fs::create_dir_all(tf2.join("broken")).unwrap();
    fs::write(tf2.join("broken/a.sav"), b"a").unwrap();
    fs::write(tf2.join("broken/b.sav"), b"b").unwrap();
    fs::set_permissions(tf2.join("broken/b.sav"), fs::Permissions::from_mode(0o000)).unwrap();
    if fs::File::open(tf2.join("broken/b.sav")).is_err() {
        assert!(copy("broken", "old.nes").is_err());
        assert!(tf2.join("old.nes/mario.nes").is_file(), "the folder it was to replace is still there");
        assert_eq!(left(""), ["broken", "old.nes", "roms"], "no partial copy left");
    }
    fs::set_permissions(tf2.join("broken/b.sav"), fs::Permissions::from_mode(0o644)).unwrap();
    // A move over a folder: the old one goes only once the new one is in place.
    ok(call(&files, &backend, "fs.external.move", &json!({ "volume": "tf2", "from": "broken", "to": "old.nes", "overwrite": true })));
    assert_eq!(left("old.nes"), ["a.sav", "b.sav"]);
    assert_eq!(left(""), ["old.nes", "roms"]);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn saves_go_to_a_zip_and_back_once_the_person_agrees() {
    let root = temp("saves");
    let saves = root.join("profile/apps").join(GAME);
    fs::create_dir_all(saves.join("slots")).unwrap();
    fs::write(saves.join("slots/1.sav"), vec![7u8; 48_210]).unwrap();
    fs::write(saves.join("config.ini"), b"level = 3\n").unwrap();
    std::os::unix::fs::symlink(root.join("secret"), saves.join("leak")).unwrap();
    fs::write(root.join("secret"), b"root's").unwrap();
    let backend = mock(&root);
    let manager = ctx(&root, Mode::App, false, &[Permission::SavesManage]);
    let listed = ok(call(&manager, &backend, "saves.list", &json!({})));
    assert_eq!(listed["saves"][0], json!({ "app_id": GAME, "name": GAME, "bytes": 48_220, "files": 2 }));
    let exported = ok(call(&manager, &backend, "saves.export", &json!({ "app_id": GAME, "dest_in_home": "Backups/overeaten.zip" })));
    let zip_path = root.join("home/Backups/overeaten.zip");
    assert_eq!(exported["path"], json!(zip_path));
    let names: Vec<String> = super::files::zip_entries(&mut fs::File::open(&zip_path).unwrap()).unwrap().into_iter().map(|e| e.name).collect();
    assert_eq!(names, ["config.ini", "slots", "slots/1.sav"], "links are left out");
    assert_eq!(code_of(call(&manager, &backend, "saves.export", &json!({ "app_id": GAME, "dest_in_home": "../x.zip" }))), code::INVALID_PARAMS);
    assert_eq!(code_of(call(&manager, &backend, "saves.export", &json!({ "app_id": GAME, "dest_in_home": "Backups/x.tar" }))), code::INVALID_PARAMS);
    // Cleared once the person agrees; the folder stays.
    assert_eq!(ok(call(&manager, &backend, "saves.clear", &json!({ "app_id": GAME }))), json!({ "cleared_bytes": 48_220 }));
    assert!(saves.is_dir() && fs::read_dir(&saves).unwrap().next().is_none());
    assert!(root.join("secret").exists());
    let restored = ok(call(&manager, &backend, "saves.import", &json!({ "app_id": GAME, "src_in_home": "Backups/overeaten.zip" })));
    assert_eq!(restored, json!({ "restored_files": 2, "bytes": 48_220 }));
    assert_eq!(fs::read(saves.join("slots/1.sav")).unwrap().len(), 48_210);
    assert_eq!(fs::read_to_string(saves.join("config.ini")).unwrap(), "level = 3\n");
    // B on the overlay: nothing happens.
    let declining = mock(&root).declining();
    assert_eq!(code_of(call(&manager, &declining, "saves.clear", &json!({ "app_id": GAME }))), code::USER_CANCELLED);
    assert!(saves.join("config.ini").exists());
    assert_eq!(code_of(call(&manager, &declining, "packages.uninstall", &json!({ "id": GAME }))), code::PERMISSION_DENIED, "packages.manage is not granted");
    let packages = ctx(&root, Mode::App, false, &[Permission::PackagesManage]);
    assert_eq!(code_of(call(&packages, &declining, "packages.uninstall", &json!({ "id": GAME }))), code::USER_CANCELLED);
    assert_eq!(code_of(call(&packages, &declining, "packages.uninstall", &json!({ "id": "io.gizlet.tailscale" }))), code::NOT_FOUND, "apps only");
    // A wrong sequence, now or earlier this boot: refused as such, with no grant to ask for.
    let locked = mock(&root).locked_out();
    for (ctx, method, params) in [
        (&manager, "saves.clear", json!({ "app_id": GAME })),
        (&manager, "saves.import", json!({ "app_id": GAME, "src_in_home": "Backups/overeaten.zip" })),
        (&packages, "packages.uninstall", json!({ "id": GAME })),
    ] {
        let error = call(ctx, &locked, method, &params).expect_err("refused");
        assert_eq!((error.code, error.permission), (code::PERMISSION_DENIED, None), "{method}");
        assert!(error.message.contains("until the handheld restarts"), "{method}: {}", error.message);
    }
    assert_eq!(fs::read_to_string(saves.join("config.ini")).unwrap(), "level = 3\n", "nothing was done");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn a_backup_with_entries_outside_its_folder_is_refused() {
    let root = temp("evil-zip");
    let backend = mock(&root);
    fs::create_dir_all(root.join("profile/apps").join(GAME)).unwrap();
    let mut zip = gizlet_packages::zip::ZipWriter::new(fs::File::create(root.join("home/evil.zip")).unwrap());
    zip.add_file("../../escape", std::time::SystemTime::now(), 2, &mut &b"hi"[..], &mut |_| {}).unwrap();
    zip.finish().unwrap();
    let manager = ctx(&root, Mode::App, false, &[Permission::SavesManage]);
    assert_eq!(code_of(call(&manager, &backend, "saves.import", &json!({ "app_id": GAME, "src_in_home": "evil.zip" }))), code::INVALID_PARAMS);
    assert!(!root.join("escape").exists());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn what_an_install_cut_short_staged_is_reclaimed_but_not_what_one_in_progress_stages() {
    const APP: &str = "dev.example.reclaim";
    let root = temp("reclaim");
    let staging = root.join("staging");
    let backend = mock(&root).staging_in(staging.clone());
    let packages = ctx(&root, Mode::App, false, &[Permission::PackagesManage]);
    let work = root.join("work");
    fs::create_dir_all(&work).unwrap();
    let built = gizlet_packages::testing::package(&work, &gizlet_packages::testing::manifest_v(APP, Some(2), Some("app")), &[]);
    fs::copy(&built, root.join("home/app.gzl")).unwrap();
    let install = || call(&packages, &backend, "packages.install_local", &json!({ "source": "home", "path": "app.gzl" }));
    let left = || {
        let mut names: Vec<String> = fs::read_dir(&staging).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    };
    // What a request killed while copying left (its app quit with FN), and the lone package an earlier
    // version staged.
    fs::create_dir_all(staging.join("install-1-cut-short")).unwrap();
    fs::write(staging.join("install-1-cut-short/package.gzl"), vec![0u8; 4096]).unwrap();
    fs::write(staging.join("install-2-old.gzl"), b"older").unwrap();
    // Another request staging now, holding the lock as one in another process does: nothing is cleared.
    let other = fs::File::options().create(true).truncate(false).write(true).open(staging.join(".lock")).unwrap();
    other.lock_shared().unwrap();
    assert_eq!(ok(install())["id"], APP);
    assert_eq!(left(), [".lock", "install-1-cut-short", "install-2-old.gzl"]);
    // Once that one has ended, or been killed, which lets its lock go: the next request clears what was left.
    drop(other);
    ok(install());
    assert_eq!(left(), [".lock"]);
    // And every boot does.
    fs::create_dir_all(staging.join("install-3-cut-short")).unwrap();
    super::files::reclaim_staging(&staging);
    assert_eq!(left(), [".lock"]);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn what_requests_cut_short_left_is_undone_once_no_other_runs() {
    use super::files::{reclaim_staging, Journal};
    let root = temp("journal");
    let staging = root.join("staging");
    let tf2 = root.join("tf2");
    fs::create_dir_all(tf2.join("games")).unwrap();
    let games = ["games".to_string()];
    let names = |dir: &Path| {
        let mut names: Vec<String> = fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    };
    let records = || names(&staging).iter().filter(|name| name.starts_with("work-")).count();
    // Requests killed midway, each leaving its record: a copy staged beside where it goes...
    let journal = Journal::hold(staging.clone()).unwrap();
    std::mem::forget(journal.note(&tf2, &games, ".gizlet-copy-1.gizlet-part", None).unwrap());
    fs::create_dir_all(tf2.join("games/.gizlet-copy-1.gizlet-part/sub")).unwrap();
    // ...a file it replaces, set aside before the copy took its name...
    std::mem::forget(journal.note(&tf2, &games, ".gizlet-old-2.gizlet-part", Some("mario.sav")).unwrap());
    fs::write(tf2.join("games/.gizlet-old-2.gizlet-part"), b"before").unwrap();
    // ...saves set aside once the restored ones took their name...
    std::mem::forget(journal.note(&tf2, &games, ".gizlet-old-3.gizlet-part", Some("zelda")).unwrap());
    fs::create_dir_all(tf2.join("games/.gizlet-old-3.gizlet-part")).unwrap();
    fs::create_dir_all(tf2.join("games/zelda")).unwrap();
    fs::write(tf2.join("games/zelda/restored.sav"), b"new").unwrap();
    // ...and a copy to a card taken out since.
    std::mem::forget(journal.note(&root.join("usb"), &games, ".gizlet-copy-4.gizlet-part", None).unwrap());
    // While a request works, nothing is undone.
    reclaim_staging(&staging);
    assert!(tf2.join("games/.gizlet-copy-1.gizlet-part").exists());
    assert_eq!(records(), 4);
    drop(journal);
    // The next request, alone: the copy goes, the replaced file is back, the saves set aside go.
    drop(Journal::hold(staging.clone()).unwrap());
    assert_eq!(names(&tf2.join("games")), ["mario.sav", "zelda"]);
    assert_eq!(fs::read(tf2.join("games/mario.sav")).unwrap(), b"before");
    assert_eq!(fs::read(tf2.join("games/zelda/restored.sav")).unwrap(), b"new");
    assert_eq!(records(), 1, "the card's, until it is back");
    // Once it is back, at boot.
    fs::create_dir_all(root.join("usb/games/.gizlet-copy-4.gizlet-part")).unwrap();
    reclaim_staging(&staging);
    assert!(!root.join("usb/games/.gizlet-copy-4.gizlet-part").exists());
    assert_eq!(records(), 0);
    // Requests that finish leave neither records nor anything hidden: a copy, a replacing move, a
    // backup and its restore.
    let backend = mock(&root).staging_in(staging.clone());
    let files = ctx(&root, Mode::App, false, &[Permission::FsExternal]);
    ok(call(&files, &backend, "fs.external.copy", &json!({ "volume": "tf2", "from": "games/mario.sav", "to": "games/luigi.sav" })));
    ok(call(&files, &backend, "fs.external.move", &json!({ "volume": "tf2", "from": "games/luigi.sav", "to": "games/mario.sav", "overwrite": true })));
    assert_eq!(names(&tf2.join("games")), ["mario.sav", "zelda"]);
    let saves = root.join("profile/apps").join(GAME);
    fs::create_dir_all(&saves).unwrap();
    fs::write(saves.join("slot.sav"), b"saved").unwrap();
    let manager = ctx(&root, Mode::App, false, &[Permission::SavesManage]);
    ok(call(&manager, &backend, "saves.export", &json!({ "app_id": GAME, "dest_in_home": "Backups/game.zip" })));
    ok(call(&manager, &backend, "saves.import", &json!({ "app_id": GAME, "src_in_home": "Backups/game.zip" })));
    assert_eq!(names(&root.join("profile/apps")), [GAME]);
    assert_eq!(names(&root.join("home/Backups")), ["game.zip"]);
    assert_eq!(records(), 0);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn a_split_package_is_installed_with_the_asset_packs_beside_it() {
    const SPLIT: &str = "dev.example.split";
    let root = temp("split");
    let backend = mock(&root);
    let packages = ctx(&root, Mode::App, false, &[Permission::PackagesManage]);
    let manifest = json!({
        "schema": 4, "kind": "app", "id": SPLIT, "name": "Split", "version": "1.0.0", "runtime": 1,
        "target": gizlet_packages::apps::device_target(), "tier": "lite", "entry": "bin/hello",
        "assets": [{ "name": "levels", "mount": "levels", "size": 6, "sha256": "a".repeat(64) }],
    });
    let work = root.join("work");
    fs::create_dir_all(&work).unwrap();
    let built = gizlet_packages::testing::package(&work, &manifest.to_string(), &[]);
    let pack = gizlet_packages::apps::asset_file(SPLIT, "levels");
    for folder in ["Downloads", "Linked"] {
        fs::create_dir_all(root.join("home").join(folder)).unwrap();
        fs::copy(&built, root.join("home").join(folder).join("split.gzl")).unwrap();
    }
    fs::write(root.join("home/Downloads").join(&pack), b"LEVELS").unwrap();
    std::os::unix::fs::symlink(root.join("home/Downloads").join(&pack), root.join("home/Linked").join(&pack)).unwrap();
    let install = |backend: &Mock, folder: &str| {
        call(&packages, backend, "packages.install_local", &json!({ "source": "home", "path": format!("{folder}/split.gzl") }))
    };
    // What a request staged is gone once it is done, whatever became of it.
    let staged = |backend: &Mock| {
        fs::read_dir(backend.staging()).into_iter().flatten().flatten().filter(|entry| entry.path().join(&pack).exists()).count()
    };
    assert_eq!(ok(install(&backend, "Downloads"))["id"], SPLIT);
    assert_eq!(backend.installed(), [(SPLIT.to_string(), vec![pack.clone()])], "the pack beside it went along");
    assert_eq!(staged(&backend), 0);
    let declining = mock(&root).declining();
    assert_eq!(code_of(install(&declining, "Downloads")), code::USER_CANCELLED);
    assert!(declining.installed().is_empty());
    assert_eq!(staged(&declining), 0);
    // A link beside it is not followed.
    assert_eq!(code_of(install(&backend, "Linked")), code::INVALID_PARAMS);
    assert_eq!(backend.installed().len(), 1);
    // None beside it: the install goes on, and reuses what is installed or says what is missing.
    fs::remove_file(root.join("home/Downloads").join(&pack)).unwrap();
    ok(install(&backend, "Downloads"));
    assert_eq!(backend.installed().last(), Some(&(SPLIT.to_string(), Vec::new())));
    let _ = fs::remove_dir_all(root);
}

/// Reads lines from the socket until one with `id`, keeping the events seen meanwhile.
fn read_answer(reader: &mut BufReader<UnixStream>, id: u64, events: &mut Vec<Value>) -> Value {
    loop {
        let mut line = String::new();
        assert!(reader.read_line(&mut line).unwrap() > 0, "the proxy hung up");
        let value: Value = serde_json::from_str(&line).unwrap();
        if value["id"] == id {
            return value;
        }
        events.push(value);
    }
}

#[test]
fn the_socket_is_the_apps_alone_and_goes_with_its_run() {
    let root = temp("socket");
    let run = root.join("run");
    fs::create_dir_all(&run).unwrap();
    let paths = Paths::under(&run);
    let uid = unsafe { libc::getuid() };
    let granted = ctx(&root, Mode::Launcher, false, &[Permission::AppsRead, Permission::StatusRead]);
    let ender: Ender = Box::new(|| {});
    let broker = HostBroker::start_in(&root.join("host"), granted.clone(), Arc::new(mock(&root)), uid, paths.clone(), ender).unwrap();
    let path = broker.path().unwrap().to_path_buf();
    assert_eq!(path, root.join("host").join(format!("{}.sock", crate::broker::socket_name(HALL))));
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    }
    let stream = UnixStream::connect(&path).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let hello: Value = serde_json::from_str(&line).unwrap();
    assert_eq!((hello["type"].as_str(), hello["mode"].as_str()), (Some("hello"), Some("launcher")));
    assert_eq!(hello["capabilities"], json!(["apps.read", "status.read"]));
    let mut events = Vec::new();
    (&stream).write_all(b"{\"id\":1,\"method\":\"apps.list\",\"params\":{}}\n").unwrap();
    assert_eq!(read_answer(&mut reader, 1, &mut events)["ok"], true);
    (&stream).write_all(b"{\"id\":2,\"method\":\"fs.external.rm\",\"params\":{\"volume\":\"tf2\",\"path\":\"x\"}}\n").unwrap();
    let refused = read_answer(&mut reader, 2, &mut events);
    assert_eq!(refused["error"], json!({ "code": "permission_denied", "permission": "fs.external", "message": "permission fs.external is not granted" }));
    // A line past 256 KiB ends the connection.
    let long = format!("{{\"id\":3,\"method\":\"apps.list\",\"params\":{{\"x\":\"{}\"}}}}\n", "a".repeat(LINE_MAX));
    let _ = (&stream).write_all(long.as_bytes());
    let mut rest = String::new();
    let _ = reader.read_line(&mut rest);
    assert!(rest.contains("invalid_params") || rest.is_empty());
    // Another user is told no: here, a proxy for a user this process is not.
    let other = HostBroker::start_in(&root.join("host2"), granted, Arc::new(mock(&root)), uid + 1, paths, Box::new(|| {})).unwrap();
    let mut refused = String::new();
    BufReader::new(UnixStream::connect(other.path().unwrap()).unwrap()).read_line(&mut refused).unwrap();
    assert!(refused.contains("\"type\":\"error\"") && refused.contains("permission_denied"), "{refused}");
    drop(other);
    drop(broker);
    assert!(!path.exists(), "the socket goes with the run");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn a_request_for_an_app_makes_the_launcher_hand_over_and_ends_it_if_it_lingers() {
    // A launcher being tried out is on the screen the same way.
    for (mode, as_launcher) in [(Mode::Launcher, LauncherMode::Launcher), (Mode::Preview, LauncherMode::Preview)] {
        asked_for_an_app_while(mode, as_launcher);
    }
}

fn asked_for_an_app_while(mode: Mode, as_launcher: LauncherMode) {
    // Short: a socket path has at most 104 bytes on macOS.
    let root = temp(if mode == Mode::Preview { "hop" } else { "hol" });
    let run = root.join("run");
    fs::create_dir_all(&run).unwrap();
    let paths = Paths::under(&run);
    let uid = unsafe { libc::getuid() };
    let ended = Arc::new(AtomicUsize::new(0));
    let counted = ended.clone();
    let ender: Ender = Box::new(move || {
        counted.fetch_add(1, Ordering::SeqCst);
    });
    let launcher = ctx(&root, mode, false, &[Permission::AppsRead]);
    let status_events = launcher.has(Permission::StatusRead);
    let backend = Arc::new(mock(&root).handing_off_in(paths.clone()));
    let broker = HostBroker::start_in(&root.join("host"), launcher, backend, uid, paths.clone(), ender).unwrap();
    let stream = UnixStream::connect(broker.path().unwrap()).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut reader = BufReader::new(stream);
    let mut hello = String::new();
    reader.read_line(&mut hello).unwrap();
    // `gizlet start`, the FN menu's 打开 or Remote Connection asks for a game.
    let pending = run.join("pending");
    fs::write(&pending, format!("{GAME}\n")).unwrap();
    fs::rename(pending, &paths.request).unwrap();
    // Preview grants status.read. The mock can announce its initial playing
    // session between hello and the watcher picking up the request.
    let deadline = Instant::now() + Duration::from_secs(5);
    let event = loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(!remaining.is_zero(), "no handoff before the deadline");
        reader.get_ref().set_read_timeout(Some(remaining)).unwrap();
        let mut line = String::new();
        assert!(reader.read_line(&mut line).unwrap() > 0, "the proxy hung up before handoff");
        let event: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(event["type"], "event");
        if event["event"] == "session.handoff" {
            break event;
        }
        assert!(status_events && event["event"] == "now_playing.changed", "unexpected event: {event}");
    };
    assert_eq!(event["data"]["next"], json!({ "kind": "app", "id": GAME, "args": [] }));
    let state = paths.read_state();
    assert_eq!(state.return_to, Some(Target::Launcher { id: HALL.into(), mode: as_launcher }));
    assert!(!paths.request.exists(), "the request is taken");
    assert_eq!(ended.load(Ordering::SeqCst), 0, "it gets time to save");
    std::thread::sleep(crate::handoff::HANDOFF_GRACE + Duration::from_millis(600));
    assert_eq!(ended.load(Ordering::SeqCst), 1, "then it is ended, once");
    drop(broker);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn a_run_without_a_socket_still_ends_when_a_program_it_runs_hands_the_screen_over() {
    let root = temp("quiet");
    let run = root.join("run");
    fs::create_dir_all(&run).unwrap();
    let paths = Paths::under(&run);
    let uid = unsafe { libc::getuid() };
    let ended = Arc::new(AtomicUsize::new(0));
    let counted = ended.clone();
    let ender: Ender = Box::new(move || {
        counted.fetch_add(1, Ordering::SeqCst);
    });
    // An app granted nothing: no socket, but the watch all the same.
    let quiet = ctx(&root, Mode::App, false, &[]);
    let broker = HostBroker::start_in(&root.join("host"), quiet, Arc::new(mock(&root)), uid, paths.clone(), ender).unwrap();
    assert!(broker.path().is_none());
    assert!(!root.join("host").exists(), "no socket, nor its folder");
    // An app it runs with `gizlet run`, granted apps.launch, asks for a game: that run ends that
    // app, and this one this app, so the session that waits for it goes on.
    paths.request(Target::App { id: GAME.into(), args: Vec::new() }, None).unwrap();
    std::thread::sleep(crate::handoff::HANDOFF_GRACE + Duration::from_millis(600));
    assert_eq!(ended.load(Ordering::SeqCst), 1, "ended, once, after the same grace");
    drop(broker);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn muting_goes_through_the_system_ui_which_mutes_as_its_mute_key_does() {
    use std::io::{Read, Write};
    let root = temp("mute");
    let socket = root.join("system-ui.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    // The service answers what it is now, `no` without a volume control, and one from before it
    // took the line answers nothing.
    let service = std::thread::spawn(move || {
        let mut said = Vec::new();
        for answer in ["muted 1", "muted 0", "no", ""] {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            stream.read_to_string(&mut line).unwrap();
            said.push(line);
            if !answer.is_empty() {
                writeln!(stream, "{answer}").unwrap();
            }
        }
        said
    });
    let device = device::Device::new(root.clone(), Paths::under(&root.join("run"))).at_system_ui(socket);
    assert!(device.set_muted(true).unwrap(), "muted, as the service says");
    assert!(!device.set_muted(false).unwrap());
    assert!(device.set_muted(false).unwrap_err().message.contains("no volume control"));
    // Unanswered, or with no service at all, the proxy mutes on its own: no mixer here.
    let alone = |result: Result<bool, Error>| match result {
        Ok(muted) => assert!(muted),
        Err(error) => assert!(error.message.contains("volume control"), "{error:?}"),
    };
    alone(device.set_muted(true));
    assert_eq!(service.join().unwrap(), ["mute 1\n", "mute 0\n", "mute 0\n", "mute 1\n"]);
    let device = device::Device::new(root.clone(), Paths::under(&root.join("run"))).at_system_ui(root.join("none.sock"));
    alone(device.set_muted(true));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn a_new_device_backend_hears_the_system_ui_and_waits_for_it_to_handle_commands() {
    use crate::system_ui::proto::Command;
    use std::io::{Read, Write};
    use std::time::{Duration, Instant};
    let root = temp("hear");
    let socket = root.join("system-ui.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let service = std::thread::spawn(move || {
        // The watch, answered a moment after it asks, as the real service may.
        let (mut watch, _) = listener.accept().unwrap();
        let mut line = String::new();
        BufReader::new(watch.try_clone().unwrap()).read_line(&mut line).unwrap();
        assert_eq!(line.trim(), "watch");
        std::thread::sleep(Duration::from_millis(150));
        let session = json!({ "id": "io.gizlet.live", "source": "app", "background": true, "state": "playing", "title": "Live", "artist": "",
            "album": "", "art": "", "duration": 0.0, "position": null, "commands": ["play", "pause"], "list": null, "current": null, "volume": 80 });
        writeln!(watch, "sessions {}", json!({ "background": "io.gizlet.live", "sessions": [session] })).unwrap();
        // A command, as the service takes one: read to the end of what is sent, handled a moment
        // later, then hung up on.
        let (mut command, _) = listener.accept().unwrap();
        let mut said = String::new();
        command.read_to_string(&mut said).unwrap();
        std::thread::sleep(Duration::from_millis(150));
        drop(command);
        // And one it never says it handled.
        let (stuck, _) = listener.accept().unwrap();
        (watch, said, stuck)
    });
    // As each `gizlet host` command does: a backend with a new watch, asked at once.
    let device = device::Device::new(root.clone(), Paths::under(&root.join("run"))).at_system_ui(socket);
    assert_eq!(device.now_playing().expect("what plays, once the service has said")["id"], "io.gizlet.live");
    assert_eq!(device.media_command("io.gizlet.other", Command::Pause).unwrap_err().code, code::NOT_FOUND);
    // A session it knows: done once the service has handled it, not as soon as it is sent.
    let started = Instant::now();
    device.media_command("io.gizlet.live", Command::Pause).unwrap();
    assert!(started.elapsed() >= Duration::from_millis(150), "{:?}", started.elapsed());
    let error = device.media_volume("io.gizlet.live", 40).unwrap_err();
    assert!(error.message.contains("did not handle it in time"), "{error:?}");
    let (_watch, said, _stuck) = service.join().unwrap();
    assert_eq!(said, "command io.gizlet.live pause\n");
    // No service at all: nothing to wait for.
    let started = Instant::now();
    let device = device::Device::new(root.clone(), Paths::under(&root.join("run"))).at_system_ui(root.join("none.sock"));
    assert!(device.now_playing().is_none());
    assert!(device.media_volume("io.gizlet.live", 40).unwrap_err().message.contains("not running"));
    assert!(started.elapsed() < Duration::from_millis(400), "{:?}", started.elapsed());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn the_cli_reads_like_the_socket() {
    let parse = |line: &str| parse_command(&line.split_whitespace().map(String::from).collect::<Vec<_>>());
    assert_eq!(parse("apps --json").unwrap(), ("apps.list", json!({})));
    assert_eq!(parse("launch io.gizlet.overeaten -- --level 2").unwrap(), ("apps.launch", json!({ "id": GAME, "args": ["--level", "2"] })));
    assert_eq!(parse("launch io.gizlet.overeaten --no-return").unwrap(), ("apps.launch", json!({ "id": GAME, "return": false })));
    assert_eq!(parse("launch --no-return io.gizlet.overeaten").unwrap(), ("apps.launch", json!({ "id": GAME, "return": false })));
    assert_eq!(
        parse("launch io.gizlet.overeaten --no-return -- --no-return --level 2").unwrap(),
        ("apps.launch", json!({ "id": GAME, "args": ["--no-return", "--level", "2"], "return": false }))
    );
    assert_eq!(
        parse("launch io.gizlet.overeaten -- --no-return").unwrap(),
        ("apps.launch", json!({ "id": GAME, "args": ["--no-return"] }))
    );
    assert_eq!(parse("resume io.gizlet.live --no-return").unwrap(), ("apps.resume", json!({ "id": "io.gizlet.live", "return": false })));
    assert_eq!(parse("open settings/wifi --no-return").unwrap(), ("system.open", json!({ "target": "settings/wifi", "return": false })));
    assert!(parse("launch --no-return").is_err());
    assert!(parse("resume --no-return").is_err());
    assert!(parse("open --no-return").is_err());
    // After `--`, every word is the app's, `--json` too; before it, `--json` is the host's.
    assert_eq!(parse("launch io.gizlet.overeaten --json -- --json --level 2").unwrap(), ("apps.launch", json!({ "id": GAME, "args": ["--json", "--level", "2"] })));
    let words = |line: &str| line.split_whitespace().map(String::from).collect::<Vec<_>>();
    assert!(json_only(&words("launch a --json -- --level 2")));
    assert!(!json_only(&words("launch a -- --json")), "the app's --json is not the host's");
    assert_eq!(parse("volume set 65").unwrap(), ("device.set_volume", json!({ "percent": 65 })));
    assert_eq!(parse("volume mute on").unwrap(), ("device.set_muted", json!({ "muted": true })));
    assert_eq!(parse("media io.gizlet.live seek 83.5").unwrap(), ("media.command", json!({ "id": "io.gizlet.live", "command": "seek", "arg": 83.5 })));
    assert_eq!(parse("fs copy tf2 a b --overwrite").unwrap(), ("fs.external.copy", json!({ "volume": "tf2", "from": "a", "to": "b", "overwrite": true })));
    assert_eq!(
        parse("fs copy tf1 a b --to-volume tf2").unwrap(),
        ("fs.external.copy", json!({ "volume": "tf1", "to_volume": "tf2", "from": "a", "to": "b", "overwrite": false }))
    );
    assert_eq!(
        parse("fs move tf1 a b --to-volume tf2 --overwrite").unwrap(),
        ("fs.external.move", json!({ "volume": "tf1", "to_volume": "tf2", "from": "a", "to": "b", "overwrite": true }))
    );
    assert_eq!(
        parse("fs move tf1 a b --overwrite --to-volume tf2").unwrap(),
        ("fs.external.move", json!({ "volume": "tf1", "to_volume": "tf2", "from": "a", "to": "b", "overwrite": true }))
    );
    for bad in [
        "fs copy tf1 a b --to-volume",
        "fs copy tf1 a b --to-volume --overwrite",
        "fs copy tf1 a b --to-volume tf2 --to-volume home",
        "fs copy tf1 a b --overwrite --overwrite",
        "fs copy --to-volume tf2 a b",
    ] {
        assert!(parse(bad).is_err(), "{bad}");
    }
    assert_eq!(parse("pkg install roms/x.gzl --external tf2").unwrap().1["source"], "external");
    assert!(parse("volume set loud").is_err());
    assert!(parse("shell").is_err());
    assert_eq!(parse("assets volumes").unwrap(), ("assets.volumes", json!({})));
    assert_eq!(
        parse("assets refresh-index --volume uuid:1234 --mode deep").unwrap(),
        ("assets.refresh_index", json!({ "volume": "uuid:1234", "mode": "deep" }))
    );
    assert_eq!(
        parse("assets scan rules/asset-rules.json --volume uuid:1234 --mode fast").unwrap(),
        ("assets.scan", json!({ "rules_path": "rules/asset-rules.json", "volume": "uuid:1234", "mode": "fast" }))
    );
    assert_eq!(
        parse("assets scan rules/asset-rules.json --cursor 42 --limit 100").unwrap(),
        ("assets.scan", json!({ "rules_path": "rules/asset-rules.json", "cursor": 42, "limit": 100 }))
    );
    assert_eq!(
        parse("store install --channel dev gizlet.io/idy/contra gizlet.io/idy/mario").unwrap(),
        ("store.install", json!({ "repos": ["gizlet.io/idy/contra", "gizlet.io/idy/mario"], "channel": "dev" }))
    );
    assert!(parse("store install").is_err());
    // Every method has a command.
    for (method, _) in METHODS {
        let covered = [
            "apps", "app a", "launch a", "resume a", "status", "downloads", "open home", "volume set 1", "volume mute off", "brightness set 50",
            "media a play", "media-vol a 1", "download-cancel a", "sleep", "fs volumes", "fs eject v token", "fs ls v p", "fs stat v p", "fs mkdir v p", "fs copy v a b",
            "fs move v a b", "fs rm v p", "saves list", "saves export a b", "saves import a b", "saves clear a", "pkg storage", "pkg install p",
            "pkg uninstall a", "assets volumes", "assets refresh-index", "assets scan rules/asset-rules.json", "store install gizlet.io/idy/contra",
        ]
        .iter()
        .any(|line| parse(line).unwrap().0 == method);
        assert!(covered, "{method}");
    }
}

#[test]
fn saves_stay_put_while_their_app_runs() {
    let root = temp("busy-saves");
    let saves = root.join("profile/apps").join(GAME);
    fs::create_dir_all(&saves).unwrap();
    fs::write(saves.join("1.sav"), b"progress").unwrap();
    let manager = ctx(&root, Mode::App, false, &[Permission::SavesManage]);
    ok(call(&manager, &mock(&root), "saves.export", &json!({ "app_id": GAME, "dest_in_home": "b.zip" })));
    // Running, as in the background, it would write its own saves back over what was restored.
    let running = mock(&root).running(&[GAME]);
    assert_eq!(code_of(call(&manager, &running, "saves.import", &json!({ "app_id": GAME, "src_in_home": "b.zip" }))), code::BUSY);
    assert_eq!(code_of(call(&manager, &running, "saves.clear", &json!({ "app_id": GAME }))), code::BUSY);
    assert_eq!(fs::read(saves.join("1.sav")).unwrap(), b"progress");
    // Reading them stays open.
    ok(call(&manager, &running, "saves.export", &json!({ "app_id": GAME, "dest_in_home": "c.zip" })));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn desktop_storage_uses_the_current_profile_and_only_the_exchange_binds() {
    use super::removable::{access, Access};
    use gizlet_packages::apps::DesktopSession;
    let root = temp("desktop-storage");
    let backend = mock(&root);
    let mut desktop = ctx(&root, Mode::App, false, &[Permission::FsExternal]);
    assert_eq!(access(&desktop), None, "ordinary apps keep their policy");
    desktop.app_id = "dev.example.desktop".into();
    desktop.desktop_session = Some(DesktopSession::Container);
    assert_eq!(access(&desktop), Some(Access::Exchange));
    assert!(call(&desktop, &backend, "fs.external.volumes", &json!({})).is_ok());
    for method in ["ls", "stat", "mkdir", "copy", "move", "rm"] {
        assert_eq!(code_of(call(&desktop, &backend, &format!("fs.external.{method}"), &json!({}))), code::PERMISSION_DENIED);
    }
    let request = json!({"volume":"usb-sda1", "token":"sda1-34-5"});
    assert_eq!(code_of(call(&desktop, &backend, "fs.external.eject", &request)), code::NOT_FOUND);
    for invalid in [json!({"volume":"tf2"}), json!({"volume":"tf2", "token":0}), json!({"volume":"tf2", "token":"x", "path":"/media/tf1"})] {
        assert_eq!(code_of(call(&desktop, &backend, "fs.external.eject", &invalid)), code::INVALID_PARAMS);
    }
    // A guarded desktop launcher keeps Exchange access in Launcher mode, and drops to SharedOnly in Preview.
    desktop.desktop_session = Some(DesktopSession::Guarded);
    desktop.mode = Mode::Launcher;
    assert_eq!(access(&desktop), Some(Access::Exchange));
    desktop.mode = Mode::Preview;
    assert_eq!(access(&desktop), Some(Access::SharedOnly));
    desktop.mode = Mode::App;
    desktop.effective.clear();
    assert_eq!(access(&desktop), Some(Access::Read));
    assert_eq!(code_of(call(&desktop, &backend, "fs.external.eject", &request)), code::PERMISSION_DENIED);
    desktop.kids = true;
    assert_eq!(access(&desktop), Some(Access::SharedOnly));
    assert_eq!(code_of(call(&desktop, &backend, "fs.external.eject", &request)), code::KIDS_MODE_BLOCKED);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn desktop_storage_cli_uses_the_live_session_and_reports_busy() {
    let (client, mut server) = UnixStream::pair().unwrap();
    let worker = std::thread::spawn(move || {
        let mut line = String::new();
        BufReader::new(&server).read_line(&mut line).unwrap();
        let request: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(request["method"], "fs.external.eject");
        assert_eq!(request["params"], json!({"volume":"tf2", "token":"generation"}));
        for reply in [
            json!({"type":"hello"}), json!({"type":"event", "event":"status.changed"}),
            json!({"id":1, "ok":false, "error":{"code":"busy", "message":"close open files"}}),
        ] {
            writeln!(server, "{reply}").unwrap();
        }
    });
    let (method, params) = parse_command(&["fs".into(), "eject".into(), "tf2".into(), "generation".into()]).unwrap();
    let error = request_storage(client, method, params).unwrap_err();
    worker.join().unwrap();
    assert_eq!(error.code, code::BUSY, "{error:?}");
}

#[test]
fn desktop_storage_resolves_live_profile_grants_again_at_each_launch() {
    use super::removable::{access, Access};
    let root = temp("desktop-profiles");
    let profiles = gizlet_base::profiles::Profiles::new(root.clone());
    let active = profiles.current_dir().unwrap();
    let other = profiles.create("Other").unwrap();
    let id = "dev.example.desktop";
    let manifest = gizlet_packages::apps::Manifest::parse(r#"{"schema":3,"kind":"app","id":"dev.example.desktop","name":"Desktop","version":"1","tier":"lite","target":"aarch64-unknown-linux-gnu","entry":"desktop","desktop_session":"guarded","permissions":["fs.external"]}"#).unwrap();
    let launch = || access(&Ctx::resolve(&root, &manifest, Mode::App, "en").unwrap());
    let mut grants = Grants::default();
    grants.set(id, Permission::FsExternal, true, "1", &[Permission::FsExternal]);
    grants.save(&Grants::path(&root.join("profiles").join(other.id))).unwrap();
    assert_eq!(launch(), Some(Access::Read));
    grants.save(&Grants::path(&active)).unwrap();
    assert_eq!(launch(), Some(Access::Exchange));
    grants.set(id, Permission::FsExternal, false, "1", &[Permission::FsExternal]);
    grants.save(&Grants::path(&active)).unwrap();
    assert_eq!(launch(), Some(Access::Read));
    fs::write(Grants::path(&active), "broken").unwrap();
    assert_eq!(launch(), Some(Access::Read));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn assets_scan_security_stateless_matching_and_zero_l2_mutation() {
    use gizlet_packages::local_assets::{self, MountedVolumes, VolumeInfo};
    use std::os::unix::fs::symlink;

    let root = temp("assets-scan-rpc");
    let prefix = root.join("data");
    let card1 = root.join("card1");
    let card2 = root.join("card2");
    let outside = root.join("outside");
    let app_id = "io.gizlet.installer-nes";
    let app_dir = prefix.join("device/packages/apps").join(app_id);

    fs::create_dir_all(app_dir.join("rules")).unwrap();
    fs::create_dir_all(card1.join("nes")).unwrap();
    fs::create_dir_all(card1.join("ports/GTA San Andreas/texdb")).unwrap();
    fs::create_dir_all(&card2).unwrap();
    fs::create_dir_all(&outside).unwrap();

    // Install fake manifest for the calling installer app so Device::app_dir resolves it.
    let manifest = json!({
        "schema": 3, "kind": "app", "id": app_id, "name": "NES Installer", "version": "1.0.0",
        "target": gizlet_packages::apps::device_target(), "tier": "lite", "entry": "bin/installer",
        "permissions": ["assets.scan", "store.install"]
    });
    fs::write(app_dir.join(gizlet_packages::apps::MANIFEST), manifest.to_string()).unwrap();

    // Create ROM inside .zip + port directory on card1; leave card2 unindexed.
    {
        let rom_bytes = b"NES\x1a\x02\x01CONTRA_RPC_TEST";
        let f = fs::File::create(card1.join("nes/Contra (U).zip")).unwrap();
        let mut zw = gizlet_packages::zip::ZipWriter::new(f);
        zw.add_file(
            "Contra.nes",
            std::time::SystemTime::UNIX_EPOCH,
            rom_bytes.len() as u64,
            &mut &rom_bytes[..],
            &mut |_| {},
        )
        .unwrap();
        zw.finish().unwrap();
    }
    fs::write(card1.join("ports/GTA San Andreas/texdb/gta3.img"), b"IMG2").unwrap();

    // Write valid rules/asset-rules.json inside app package.
    let rules_json = json!({
        "schema": 1,
        "slug": "nes",
        "entries": [
            {
                "repo": "gizlet.io/idy/contra",
                "id": "io.gizlet.s.contra",
                "name": "Contra",
                "asset": "rom",
                "kind": "file",
                "detect": [{ "extensions": [".nes"], "checks": [{ "contains": "CONTRA_RPC_TEST" }] }]
            },
            {
                "repo": "gizlet.io/idy/gta-sa",
                "id": "io.gizlet.gta-sa",
                "name": "GTA SA",
                "asset": "gamedata",
                "kind": "dir",
                "detect": [{ "dirs": ["GTA San Andreas"], "files": ["texdb/gta3.img"] }]
            }
        ]
    });
    fs::write(app_dir.join("rules/asset-rules.json"), rules_json.to_string()).unwrap();

    // Escape targets & oversized file for security tests.
    fs::write(outside.join("secret.json"), rules_json.to_string()).unwrap();
    symlink(outside.join("secret.json"), app_dir.join("rules/escape-file.json")).unwrap();
    symlink(&outside, app_dir.join("escape-dir")).unwrap();
    fs::write(
        app_dir.join("rules/too-big.json"),
        vec![b' '; assets_store::MAX_RULES_BYTES + 1],
    )
    .unwrap();
    fs::write(app_dir.join("rules/bad-schema.json"), r#"{"schema":2,"entries":[]}"#).unwrap();

    // Seed L2/L3 files to assert ZERO mutation (content + mtime).
    let rules_p = local_assets::rules_path(&prefix);
    let index_p = local_assets::index_path(&prefix);
    let bindings_p = local_assets::bindings_path(&prefix);
    fs::create_dir_all(rules_p.parent().unwrap()).unwrap();
    fs::write(&rules_p, r#"{"schema":2,"updated_at":"2026-01-01T00:00:00Z","entries":[]}"#).unwrap();
    fs::write(&index_p, r#"{"schema":1,"volumes":{}}"#).unwrap();
    fs::write(&bindings_p, r#"{"schema":1,"apps":{}}"#).unwrap();
    let rules_before = (fs::read(&rules_p).unwrap(), fs::metadata(&rules_p).unwrap().modified().unwrap());
    let index_before = (fs::read(&index_p).unwrap(), fs::metadata(&index_p).unwrap().modified().unwrap());
    let bindings_before = (fs::read(&bindings_p).unwrap(), fs::metadata(&bindings_p).unwrap().modified().unwrap());

    let mounted = MountedVolumes::from_volumes(vec![
        VolumeInfo { key: "uuid:CARD-1".into(), label: "EASYROMS".into(), mount_root: fs::canonicalize(&card1).unwrap() },
        VolumeInfo { key: "uuid:CARD-2".into(), label: "USB-DISK".into(), mount_root: fs::canonicalize(&card2).unwrap() },
    ]);
    let backend = device::Device::new(prefix.clone(), Paths::under(&root.join("run"))).with_asset_volumes(mounted);

    let mut scanner = ctx(&root, Mode::App, false, &[Permission::AssetsScan]);
    scanner.app_id = app_id.into();
    let no_perm = ctx(&root, Mode::App, false, &[Permission::AppsRead]);
    let kids = ctx(&root, Mode::App, true, &[Permission::AssetsScan]);

    // Permission & kids mode enforcement.
    assert_eq!(code_of(call(&no_perm, &backend, "assets.volumes", &json!({}))), code::PERMISSION_DENIED);
    assert_eq!(code_of(call(&kids, &backend, "assets.volumes", &json!({}))), code::KIDS_MODE_BLOCKED);
    assert_eq!(code_of(call(&kids, &backend, "assets.refresh_index", &json!({}))), code::KIDS_MODE_BLOCKED);
    assert_eq!(code_of(call(&kids, &backend, "assets.scan", &json!({ "rules_path": "rules/asset-rules.json" }))), code::KIDS_MODE_BLOCKED);

    // Volumes before indexing.
    let vols = ok(call(&scanner, &backend, "assets.volumes", &json!({})));
    assert_eq!(vols["volumes"].as_array().unwrap().len(), 2);
    assert_eq!(vols["volumes"][0]["indexed"], false);

    // Refresh L1 ONLY for card1.
    let refreshed = ok(call(&scanner, &backend, "assets.refresh_index", &json!({ "volume": "uuid:CARD-1", "mode": "fast" })));
    assert_eq!(refreshed["volumes_refreshed"], 1);
    assert_eq!(refreshed["indexed_files"], 2);
    assert_eq!(refreshed["indexed_zips"], 1);

    // Valid assets.scan succeeds and hides host mount prefixes.
    let scan = ok(call(&scanner, &backend, "assets.scan", &json!({ "rules_path": "rules/asset-rules.json", "mode": "fast" })));
    assert_eq!(scan["unindexed_volumes"], json!([{ "key": "uuid:CARD-2", "label": "USB-DISK" }]));
    let results = scan["results"].as_array().unwrap();
    assert_eq!(results.len(), 2);
    assert_eq!(results[0]["id"], "io.gizlet.s.contra");
    assert_eq!(results[0]["matches"][0]["volume"], "uuid:CARD-1");
    assert_eq!(results[0]["matches"][0]["label"], "EASYROMS");
    assert_eq!(results[0]["matches"][0]["display_path"], "nes/Contra (U).zip");
    assert_eq!(results[0]["matches"][0]["zip_entry"], "Contra.nes");
    assert_eq!(results[1]["id"], "io.gizlet.gta-sa");
    assert_eq!(results[1]["matches"][0]["display_path"], "ports/GTA San Andreas");
    assert!(results[1]["matches"][0].get("zip_entry").is_none());

    // Security rejections: absolute, .., ., backslash, NUL, symlink file, symlink dir, >2MiB, bad schema.
    for bad in [
        "/etc/passwd",
        "../secret.json",
        "rules/../../secret.json",
        "./rules/asset-rules.json",
        "rules\\asset-rules.json",
        "rules/a\0b.json",
        "rules/escape-file.json",
        "escape-dir/secret.json",
        "rules/too-big.json",
        "rules/bad-schema.json",
        "rules",
    ] {
        assert_eq!(
            code_of(call(&scanner, &backend, "assets.scan", &json!({ "rules_path": bad }))),
            code::INVALID_PARAMS,
            "expected INVALID_PARAMS for rules_path={bad:?}"
        );
    }

    // Verify ZERO mutation to L2 and L3.
    assert_eq!((fs::read(&rules_p).unwrap(), fs::metadata(&rules_p).unwrap().modified().unwrap()), rules_before);
    assert_eq!((fs::read(&index_p).unwrap(), fs::metadata(&index_p).unwrap().modified().unwrap()), index_before);
    assert_eq!((fs::read(&bindings_p).unwrap(), fs::metadata(&bindings_p).unwrap().modified().unwrap()), bindings_before);

    let _ = fs::remove_dir_all(root);
}

#[test]
fn assets_scan_paginates_large_results_within_line_max_over_socket() {
    use std::collections::BTreeSet;

    // Short temp dir name so the Unix socket path stays under macOS's 104-byte limit.
    let root = temp("aspg");
    let app_dir = root.join("app");
    let card = root.join("c");
    let nested = card.join("roms/nes/very-long-archive-collection-folder-segment-to-exercise-response-budget-pagination");
    fs::create_dir_all(app_dir.join("rules")).unwrap();
    fs::create_dir_all(&nested).unwrap();

    // 1. Write 900 ROM files + 11 duplicate copies of entry 0 so unpaginated JSON exceeds LINE_MAX (256 KiB).
    let total = 900usize;
    let mut entries = Vec::with_capacity(total);
    for i in 0..total {
        let marker = format!("ROM_PAGE_MARKER_{i:04}");
        let name = format!("game_{i:04}_super_extended_collection_edition_rev_a.nes");
        let payload = format!("NES\x1a\x02\x01{marker}");
        fs::write(nested.join(&name), payload.as_bytes()).unwrap();
        if i == 0 {
            // 11 extra variants (12 total) to verify per-entry match capping (<= MAX_MATCHES_PER_ENTRY).
            for v in 1..=11 {
                let dup = format!("game_0000_super_extended_collection_edition_variant_{v:02}.nes");
                fs::write(nested.join(dup), payload.as_bytes()).unwrap();
            }
        }
        entries.push(json!({
            "repo": format!("gizlet.io/idy/nes-collection-rom-title-{i:04}-extended-slug"),
            "id": format!("io.gizlet.s.pagetest{i:04}"),
            "name": format!("Game {i:04}"),
            "asset": "rom",
            "kind": "file",
            "detect": [{ "extensions": [".nes"], "checks": [{ "contains": marker }] }]
        }));
    }
    fs::write(
        app_dir.join("rules/asset-rules.json"),
        serde_json::to_vec(&json!({ "schema": 1, "entries": entries })).unwrap(),
    )
    .unwrap();

    let backend = Arc::new(
        Mock::new(
            apps(),
            vec![Volume::new("tf2", fs::canonicalize(&card).unwrap())],
            root.join("home"),
            root.join("profile/apps"),
        )
        .with_app_dir(app_dir),
    );
    let scanner = ctx(&root, Mode::App, false, &[Permission::AssetsScan]);
    let refreshed = ok(call(&scanner, backend.as_ref(), "assets.refresh_index", &json!({ "mode": "fast" })));
    assert_eq!(refreshed["volumes_refreshed"], 1);

    // Serve over a real HostBroker Unix socket so both server and client enforce LINE_MAX (256 KiB).
    let uid = unsafe { libc::getuid() };
    let paths = Paths::under(&root.join("s"));
    let broker = HostBroker::start_in(&root.join("h"), scanner, backend, uid, paths, Box::new(|| {})).unwrap();
    let sock = broker.path().unwrap().to_path_buf();
    let stream = UnixStream::connect(&sock).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut hello = String::new();
    reader.read_line(&mut hello).unwrap();

    // 2. Paginate through all 450 entries using next_cursor, verifying every NDJSON line <= LINE_MAX.
    let mut cursor: Option<u64> = None;
    let mut pages = 0usize;
    let mut seen_ids: BTreeSet<String> = BTreeSet::new();
    let mut req_id = 1u64;
    let mut entry0_matches = 0usize;
    loop {
        let mut params = json!({ "rules_path": "rules/asset-rules.json", "mode": "fast" });
        if let Some(c) = cursor {
            params["cursor"] = json!(c);
        }
        let req = json!({ "id": req_id, "method": "assets.scan", "params": params });
        (&stream).write_all(format!("{req}\n").as_bytes()).unwrap();

        let mut raw_line = Vec::new();
        let len = (&mut reader)
            .take(LINE_MAX as u64 + 1)
            .read_until(b'\n', &mut raw_line)
            .unwrap();
        assert!(len > 0 && len <= LINE_MAX, "page {pages} exceeded LINE_MAX: {len} > {LINE_MAX}");
        let reply: Value = serde_json::from_slice(&raw_line).unwrap();
        assert_eq!(reply["id"], req_id);
        assert_eq!(reply["ok"], true, "unexpected error: {reply}");
        let res = &reply["result"];
        assert_eq!(res["total_entries"], total);
        let batch = res["results"].as_array().unwrap();
        assert!(!batch.is_empty(), "every page before completion must make forward progress");
        for item in batch {
            let id = item["id"].as_str().unwrap().to_string();
            let matches = item["matches"].as_array().unwrap();
            assert!(!matches.is_empty() && matches.len() <= super::assets_store::MAX_MATCHES_PER_ENTRY);
            if id == "io.gizlet.s.pagetest0000" {
                entry0_matches = matches.len();
            }
            assert!(seen_ids.insert(id), "duplicate entry emitted across pages");
        }
        pages += 1;
        req_id += 1;
        match res.get("next_cursor").and_then(Value::as_u64) {
            Some(next) => {
                if let Some(prev) = cursor {
                    assert!(next > prev, "next_cursor must strictly advance ({next} <= {prev})");
                }
                cursor = Some(next);
            }
            None => break,
        }
    }
    assert!(pages >= 2, "expected multiple pages under 192 KiB response cap, got {pages}");
    assert_eq!(seen_ids.len(), total, "pagination must return every matched entry without loss");
    assert_eq!(entry0_matches, super::assets_store::MAX_MATCHES_PER_ENTRY);

    // 3. Explicit `limit` parameter also paginates cleanly and invalid cursor/limit are rejected.
    let req = json!({ "id": req_id, "method": "assets.scan", "params": { "rules_path": "rules/asset-rules.json", "limit": 5 } });
    (&stream).write_all(format!("{req}\n").as_bytes()).unwrap();
    let mut raw_line = Vec::new();
    let len = (&mut reader).take(LINE_MAX as u64 + 1).read_until(b'\n', &mut raw_line).unwrap();
    assert!(len > 0 && len <= LINE_MAX);
    let limited: Value = serde_json::from_slice(&raw_line).unwrap();
    assert_eq!(limited["result"]["results"].as_array().unwrap().len(), 5);
    assert_eq!(limited["result"]["next_cursor"], 5);

    req_id += 1;
    let bad_req = json!({ "id": req_id, "method": "assets.scan", "params": { "rules_path": "rules/asset-rules.json", "limit": 0 } });
    (&stream).write_all(format!("{bad_req}\n").as_bytes()).unwrap();
    raw_line.clear();
    reader.read_until(b'\n', &mut raw_line).unwrap();
    let err: Value = serde_json::from_slice(&raw_line).unwrap();
    assert_eq!(err["ok"], false);
    assert_eq!(err["error"]["code"], code::INVALID_PARAMS);

    drop(stream);
    drop(broker);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn store_install_validates_dedupes_confirms_once_and_enqueues_sequentially() {
    use std::collections::BTreeMap;

    let root = temp("store-install-rpc");
    let installer = ctx(&root, Mode::App, false, &[Permission::StoreInstall]);
    let no_perm = ctx(&root, Mode::App, false, &[Permission::AssetsScan]);
    let kids = ctx(&root, Mode::App, true, &[Permission::StoreInstall]);

    let mut offers = BTreeMap::new();
    offers.insert(
        "gizlet.io/idy/contra".into(),
        StoreInstallResolution::Ready(ResolvedStoreInstall {
            repo: "gizlet.io/idy/contra".into(),
            id: "io.gizlet.s.contra".into(),
            name: "Contra".into(),
            kind: gizlet_packages::apps::Kind::App,
            version: "1.0.0".into(),
            channel: gizlet_packages::store::Channel::Stable,
            size_bytes: 2_000_000,
            runtimes: vec![("io.gizlet.runtime-rag".into(), 10_000_000)],
        }),
    );
    offers.insert(
        "gizlet.io/idy/mario".into(),
        StoreInstallResolution::Ready(ResolvedStoreInstall {
            repo: "gizlet.io/idy/mario".into(),
            id: "io.gizlet.s.mario".into(),
            name: "Mario".into(),
            kind: gizlet_packages::apps::Kind::App,
            version: "1.0.0".into(),
            channel: gizlet_packages::store::Channel::Stable,
            size_bytes: 3_000_000,
            runtimes: vec![("io.gizlet.runtime-rag".into(), 10_000_000)],
        }),
    );
    offers.insert("gizlet.io/idy/installed".into(), StoreInstallResolution::AlreadyInstalled);
    offers.insert("github.com/gizlet/runtime-rag".into(), StoreInstallResolution::DisallowedKind("runtime".into()));
    offers.insert("github.com/gizlet/tailscale".into(), StoreInstallResolution::DisallowedKind("service".into()));
    offers.insert("gizlet.io/idy/missing".into(), StoreInstallResolution::Unavailable("not found".into()));

    let backend = mock(&root).with_store_offers(offers.clone());

    // Permission & kids mode checks.
    assert_eq!(code_of(call(&no_perm, &backend, "store.install", &json!({ "repos": ["gizlet.io/idy/contra"] }))), code::PERMISSION_DENIED);
    assert_eq!(code_of(call(&kids, &backend, "store.install", &json!({ "repos": ["gizlet.io/idy/contra"] }))), code::KIDS_MODE_BLOCKED);

    // Input validation: empty, >200, invalid repo key, invalid channel, direct runtime/service.
    assert_eq!(code_of(call(&installer, &backend, "store.install", &json!({ "repos": [] }))), code::INVALID_PARAMS);
    let too_many: Vec<String> = (0..201).map(|i| format!("gizlet.io/idy/game-{i}")).collect();
    assert_eq!(code_of(call(&installer, &backend, "store.install", &json!({ "repos": too_many }))), code::INVALID_PARAMS);
    assert_eq!(code_of(call(&installer, &backend, "store.install", &json!({ "repos": ["not-a-repo"] }))), code::INVALID_PARAMS);
    assert_eq!(code_of(call(&installer, &backend, "store.install", &json!({ "repos": ["gizlet.io/idy/contra"], "channel": "nightly" }))), code::INVALID_PARAMS);
    assert_eq!(code_of(call(&installer, &backend, "store.install", &json!({ "repos": ["github.com/gizlet/runtime-rag"] }))), code::INVALID_PARAMS);
    assert_eq!(code_of(call(&installer, &backend, "store.install", &json!({ "repos": ["github.com/gizlet/tailscale"] }))), code::INVALID_PARAMS);

    // Already-installed only -> succeeds without prompting confirmation.
    let res = ok(call(&installer, &backend, "store.install", &json!({ "repos": ["gizlet.io/idy/installed"] })));
    assert_eq!(res, json!({ "accepted": true, "queued": [], "already_installed": ["gizlet.io/idy/installed"], "rejected": [] }));
    assert!(backend.confirmations().is_empty());

    // Batch with duplicates, already_installed, and unavailable -> ONE confirmation with deduped runtime bytes, sequential enqueue.
    let res = ok(call(
        &installer,
        &backend,
        "store.install",
        &json!({
            "repos": [
                "gizlet.io/idy/contra",
                "gizlet.io/idy/installed",
                "gizlet.io/idy/mario",
                "gizlet.io/idy/contra",
                "gizlet.io/idy/missing"
            ],
            "channel": "stable"
        }),
    ));
    assert_eq!(
        res,
        json!({
            "accepted": true,
            "queued": ["gizlet.io/idy/contra", "gizlet.io/idy/mario"],
            "already_installed": ["gizlet.io/idy/installed"],
            "rejected": ["gizlet.io/idy/missing"]
        })
    );
    let confirms = backend.confirmations();
    assert_eq!(confirms.len(), 1, "batch must prompt ONE confirmation");
    assert_eq!(confirms[0].size_bytes, 15_000_000, "2M + 3M + 10M deduped runtime");
    assert!(confirms[0].detail.as_deref().unwrap_or("").contains("io.gizlet.runtime-rag"));
    let queued: Vec<String> = backend.queued_store_installs().into_iter().map(|i| i.repo).collect();
    assert_eq!(queued, vec!["gizlet.io/idy/contra", "gizlet.io/idy/mario"]);

    // Declined / locked-out do not enqueue.
    let declined = mock(&root).with_store_offers(offers.clone()).declining();
    assert_eq!(code_of(call(&installer, &declined, "store.install", &json!({ "repos": ["gizlet.io/idy/contra"] }))), code::USER_CANCELLED);
    assert!(declined.queued_store_installs().is_empty());

    let locked = mock(&root).with_store_offers(offers).locked_out();
    assert_eq!(code_of(call(&installer, &locked, "store.install", &json!({ "repos": ["gizlet.io/idy/contra"] }))), code::PERMISSION_DENIED);
    assert!(locked.queued_store_installs().is_empty());

    let _ = fs::remove_dir_all(root);
}

#[test]
fn store_install_defers_pushes_confirm_handoff_and_broadcasts_before_reply() {
    use std::collections::BTreeMap;

    // Short temp dir name so the Unix socket path stays under macOS's 104-byte limit.
    let root = temp("sdef");
    let run = root.join("r");
    fs::create_dir_all(&run).unwrap();
    let paths = Paths::under(&run);
    // Pretend a custom launcher launched this installer app.
    let outer = Target::Launcher { id: HALL.into(), mode: LauncherMode::Launcher };
    paths
        .write_state(&crate::handoff::State { return_to: Some(outer.clone()), ..Default::default() })
        .unwrap();

    let mut offers = BTreeMap::new();
    offers.insert(
        "gizlet.io/idy/contra".into(),
        StoreInstallResolution::Ready(ResolvedStoreInstall {
            repo: "gizlet.io/idy/contra".into(),
            id: "io.gizlet.s.contra".into(),
            name: "Contra".into(),
            kind: gizlet_packages::apps::Kind::App,
            version: "1.0.0".into(),
            channel: gizlet_packages::store::Channel::Stable,
            size_bytes: 2_000_000,
            runtimes: Vec::new(),
        }),
    );

    let installer = ctx(&root, Mode::App, false, &[Permission::StoreInstall, Permission::SystemOpen, Permission::SavesManage]);
    let backend = Arc::new(mock(&root).with_store_offers(offers).deferring().handing_off_in(paths.clone()));

    // Apps cannot open the internal `confirm` page directly via system.open.
    assert_eq!(
        code_of(call(&installer, backend.as_ref(), "system.open", &json!({ "target": "confirm" }))),
        code::INVALID_PARAMS
    );

    // Non-install confirmations without a hardware overlay report io_error, not user_cancelled.
    let save_dir = root.join("profile/apps").join(GAME);
    fs::create_dir_all(&save_dir).unwrap();
    fs::write(save_dir.join("slot.sav"), b"data").unwrap();
    assert_eq!(
        code_of(call(&installer, backend.as_ref(), "saves.clear", &json!({ "app_id": GAME }))),
        code::IO_ERROR
    );

    let uid = unsafe { libc::getuid() };
    let broker = HostBroker::start_in(&root.join("h"), installer, backend.clone(), uid, paths.clone(), Box::new(|| {})).unwrap();
    let stream = UnixStream::connect(broker.path().unwrap()).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    assert!(line.contains("\"type\":\"hello\""));

    (&stream)
        .write_all(format!("{}\n", json!({ "id": 7, "method": "store.install", "params": { "repos": ["gizlet.io/idy/contra"] } })).as_bytes())
        .unwrap();

    // `session.handoff` is broadcast immediately BEFORE the RPC response line so older apps also exit cleanly.
    let mut first = String::new();
    reader.read_line(&mut first).unwrap();
    let ev: Value = serde_json::from_str(&first).unwrap();
    assert_eq!(ev["type"], "event");
    assert_eq!(ev["event"], "session.handoff");
    assert_eq!(ev["data"]["next"], json!({ "kind": "system", "target": "confirm" }));

    let mut second = String::new();
    reader.read_line(&mut second).unwrap();
    let reply: Value = serde_json::from_str(&second).unwrap();
    assert_eq!(reply["id"], 7);
    assert_eq!(reply["ok"], true);
    assert_eq!(
        reply["result"],
        json!({
            "accepted": false,
            "deferred": true,
            "handoff": "exit_to_system",
            "queued": [],
            "already_installed": [],
            "rejected": []
        })
    );
    assert!(backend.queued_store_installs().is_empty(), "deferred confirm must not enqueue yet");

    let state = paths.read_state();
    assert_eq!(state.next, Some(Target::System { target: "confirm".into() }));
    assert_eq!(state.return_to, Some(Target::App { id: HALL.into(), args: Vec::new() }));
    assert_eq!(state.return_stack, vec![outer]);

    drop(stream);
    drop(broker);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn clearing_saves_does_not_restore_legacy_progress_on_the_next_launch() {
    use gizlet_packages::apps::home;
    let root = temp("home-clear");
    let apps = root.join("apps");
    let legacy = root.join("home");
    let id = "dev.example.game";
    let saves = apps.join(id);
    fs::create_dir_all(&saves).unwrap();
    fs::create_dir_all(legacy.join(".local/share/Example/Game")).unwrap();
    let slot = ".local/share/Example/Game/slot.sav";
    fs::write(legacy.join(slot), b"level 8").unwrap();
    let game = gizlet_base::users::Credentials::app(20113);
    let home = home::prepare(&saves, &game, true, "Game").unwrap();
    assert_eq!(fs::read(home.join(slot)).unwrap(), b"level 8");
    let manager = Ctx {
        app_id: "dev.example.manager".into(), mode: Mode::App, args: Vec::new(), desktop_session: None, kids: false,
        profile_dir: root.clone(), profile_id: "0123456789abcdef".into(), lang: "en".into(),
        effective: [Permission::SavesManage].into(), without_kids: Default::default(),
    };
    let backend = || Mock::new(Vec::new(), Vec::new(), legacy.clone(), apps.clone());
    let params = serde_json::json!({"app_id": id});
    assert!(call(&manager, &backend().declining(), "saves.clear", &params).is_err());
    assert_eq!(fs::read(home.join(slot)).unwrap(), b"level 8");
    for _ in 0..2 {
        call(&manager, &backend(), "saves.clear", &params).unwrap();
        assert!(fs::read_dir(&saves).unwrap().next().is_none());
        let fresh = home::prepare(&saves, &game, true, "Game").unwrap();
        assert!(fs::read_dir(fresh).unwrap().next().is_none());
        assert_eq!(fs::read(legacy.join(slot)).unwrap(), b"level 8");
    }
    let _ = fs::remove_dir_all(root);
}

#[test]
fn cross_volume_copy_and_move_handle_rw_ro_overwrite_and_failures() {
    use std::os::unix::fs::PermissionsExt;

    let root = temp("cross-volume");
    let tf2 = root.join("tf2");
    let home = root.join("home");
    let usb = root.join("usb-sda1");
    let staging = root.join("staging");
    for dir in [&tf2, &home, &usb] {
        fs::create_dir_all(dir).unwrap();
    }
    fs::create_dir_all(tf2.join("roms/nes")).unwrap();
    fs::write(tf2.join("roms/nes/mario.nes"), b"MARIO").unwrap();
    fs::write(root.join("secret"), b"root-secret").unwrap();
    std::os::unix::fs::symlink(root.join("secret"), tf2.join("roms/nes/escape")).unwrap();
    fs::create_dir_all(home.join("roms/sub")).unwrap();
    fs::write(home.join("notes.txt"), b"hello home").unwrap();
    fs::create_dir_all(usb.join("pack/sub")).unwrap();
    fs::write(usb.join("pack/sub/game.gba"), b"GBA-ROM").unwrap();

    let backend = Mock::new(
        apps(),
        vec![
            Volume::new("tf2", tf2.clone()),
            Volume::new("home", home.clone()),
            Volume::read_only("usb-sda1", usb.clone()),
        ],
        home.clone(),
        root.join("profile/apps"),
    )
    .staging_in(staging.clone());
    let files = ctx(&root, Mode::App, false, &[Permission::FsExternal]);

    // `fs.external.volumes` surfaces read_only per volume.
    let vols = ok(call(&files, &backend, "fs.external.volumes", &json!({})));
    let ro = |id: &str| {
        vols["volumes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["id"] == id)
            .unwrap()["read_only"]
            .as_bool()
            .unwrap()
    };
    assert!(!ro("tf2"));
    assert!(!ro("home"));
    assert!(ro("usb-sda1"));

    // Cross-volume copy allows identical and prefix-overlapping relative paths across volumes.
    ok(call(
        &files,
        &backend,
        "fs.external.copy",
        &json!({ "volume": "tf2", "to_volume": "home", "from": "roms/nes/mario.nes", "to": "roms/mario.nes" }),
    ));
    assert_eq!(fs::read(home.join("roms/mario.nes")).unwrap(), b"MARIO");
    assert!(tf2.join("roms/nes/mario.nes").is_file(), "copy keeps source");

    ok(call(
        &files,
        &backend,
        "fs.external.copy",
        &json!({ "volume": "tf2", "to_volume": "home", "from": "roms", "to": "roms/sub/roms" }),
    ));
    assert_eq!(fs::read(home.join("roms/sub/roms/nes/mario.nes")).unwrap(), b"MARIO");
    assert!(!home.join("roms/sub/roms/nes/escape").exists(), "symlinks are omitted from cross-volume copies");

    // Explicit same-volume `to_volume` and `to_volume: null` behave identically to single-volume calls.
    ok(call(
        &files,
        &backend,
        "fs.external.copy",
        &json!({ "volume": "home", "to_volume": "home", "from": "notes.txt", "to": "notes-copy.txt" }),
    ));
    ok(call(
        &files,
        &backend,
        "fs.external.move",
        &json!({ "volume": "home", "to_volume": Value::Null, "from": "notes-copy.txt", "to": "notes-moved.txt" }),
    ));
    assert_eq!(fs::read(home.join("notes-moved.txt")).unwrap(), b"hello home");
    assert!(!home.join("notes-copy.txt").exists());

    // Cross-volume overwrite guard and atomic replacement (file and directory).
    assert_eq!(
        code_of(call(
            &files,
            &backend,
            "fs.external.copy",
            &json!({ "volume": "home", "to_volume": "tf2", "from": "notes.txt", "to": "roms/nes/mario.nes" }),
        )),
        code::INVALID_PARAMS
    );
    assert_eq!(fs::read(tf2.join("roms/nes/mario.nes")).unwrap(), b"MARIO");

    // Cross-volume directory move refuses symlinks/special entries up front (zero destination changes),
    // while same-volume move preserves symlinks and cross-volume copy omits them.
    fs::write(home.join("keep-target"), b"KEEP").unwrap();
    let err = call(
        &files,
        &backend,
        "fs.external.move",
        &json!({ "volume": "tf2", "to_volume": "home", "from": "roms", "to": "keep-target", "overwrite": true }),
    )
    .unwrap_err();
    assert_eq!(err.code, code::INVALID_PARAMS);
    assert!(err.message.contains("symbolic link"), "{err:?}");
    assert_eq!(fs::read(home.join("keep-target")).unwrap(), b"KEEP", "destination stays untouched");
    assert!(tf2.join("roms/nes/escape").symlink_metadata().unwrap().file_type().is_symlink());
    assert!(root.join("secret").exists());

    // Same-volume move preserves symlinks inside the folder.
    ok(call(
        &files,
        &backend,
        "fs.external.move",
        &json!({ "volume": "tf2", "from": "roms", "to": "roms-renamed" }),
    ));
    assert!(tf2.join("roms-renamed/nes/escape").symlink_metadata().unwrap().file_type().is_symlink());
    // Remove the symlink so cross-volume directory move of plain files succeeds cleanly.
    fs::remove_file(tf2.join("roms-renamed/nes/escape")).unwrap();

    // Cross-volume move of a file and a folder (verifies source removal only after publish).
    ok(call(
        &files,
        &backend,
        "fs.external.move",
        &json!({ "volume": "home", "to_volume": "tf2", "from": "notes-moved.txt", "to": "notes.txt" }),
    ));
    assert_eq!(fs::read(tf2.join("notes.txt")).unwrap(), b"hello home");
    assert!(!home.join("notes-moved.txt").exists());

    ok(call(
        &files,
        &backend,
        "fs.external.move",
        &json!({ "volume": "tf2", "to_volume": "home", "from": "roms-renamed", "to": "moved-roms" }),
    ));
    assert_eq!(fs::read(home.join("moved-roms/nes/mario.nes")).unwrap(), b"MARIO");
    assert!(!tf2.join("roms-renamed").exists(), "cross-volume move removes source tree");
    assert!(root.join("secret").exists());

    // FIFO inside a directory is also refused for cross-volume move.
    fs::create_dir_all(tf2.join("with-fifo")).unwrap();
    let fifo = std::ffi::CString::new(tf2.join("with-fifo/pipe").to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o644) }, 0);
    assert_eq!(
        code_of(call(
            &files,
            &backend,
            "fs.external.move",
            &json!({ "volume": "tf2", "to_volume": "home", "from": "with-fifo", "to": "moved-fifo" }),
        )),
        code::INVALID_PARAMS
    );
    assert!(!home.join("moved-fifo").exists());
    assert!(tf2.join("with-fifo/pipe").symlink_metadata().is_ok());
    fs::remove_dir_all(tf2.join("with-fifo")).unwrap();

    // Overwrite a file with a directory across volumes.
    ok(call(
        &files,
        &backend,
        "fs.external.move",
        &json!({ "volume": "home", "to_volume": "tf2", "from": "moved-roms", "to": "notes.txt", "overwrite": true }),
    ));
    assert_eq!(fs::read(tf2.join("notes.txt/nes/mario.nes")).unwrap(), b"MARIO");
    assert!(!home.join("moved-roms").exists());

    // Read-only USB drive: copy OUT succeeds; move OUT, copy/move IN, mkdir, rm fail up front.
    ok(call(
        &files,
        &backend,
        "fs.external.copy",
        &json!({ "volume": "usb-sda1", "to_volume": "tf2", "from": "pack", "to": "from-usb" }),
    ));
    assert_eq!(fs::read(tf2.join("from-usb/sub/game.gba")).unwrap(), b"GBA-ROM");
    assert_eq!(fs::read(usb.join("pack/sub/game.gba")).unwrap(), b"GBA-ROM");

    ok(call(
        &files,
        &backend,
        "fs.external.copy",
        &json!({ "volume": "usb-sda1", "to_volume": "home", "from": "pack/sub/game.gba", "to": "game.gba" }),
    ));
    assert_eq!(fs::read(home.join("game.gba")).unwrap(), b"GBA-ROM");

    // `move` out of a read-only drive fails before touching the destination (even with overwrite: true).
    fs::write(tf2.join("keep.gba"), b"EXISTING").unwrap();
    let err = call(
        &files,
        &backend,
        "fs.external.move",
        &json!({ "volume": "usb-sda1", "to_volume": "tf2", "from": "pack/sub/game.gba", "to": "keep.gba", "overwrite": true }),
    )
    .unwrap_err();
    assert_eq!(err.code, code::IO_ERROR);
    assert!(err.message.contains("read-only"), "{err:?}");
    assert_eq!(fs::read(tf2.join("keep.gba")).unwrap(), b"EXISTING");
    assert!(usb.join("pack/sub/game.gba").is_file());

    for (method, params) in [
        ("fs.external.copy", json!({ "volume": "tf2", "to_volume": "usb-sda1", "from": "keep.gba", "to": "copy.gba" })),
        ("fs.external.move", json!({ "volume": "tf2", "to_volume": "usb-sda1", "from": "keep.gba", "to": "copy.gba" })),
        ("fs.external.mkdir", json!({ "volume": "usb-sda1", "path": "newdir" })),
        ("fs.external.rm", json!({ "volume": "usb-sda1", "path": "pack", "recursive": true })),
    ] {
        let err = call(&files, &backend, method, &params).unwrap_err();
        assert_eq!(err.code, code::IO_ERROR, "{method} {params}: {err:?}");
        assert!(err.message.contains("read-only"), "{method} {params}: {err:?}");
    }
    assert!(tf2.join("keep.gba").is_file());
    assert!(!usb.join("copy.gba").exists());
    assert!(usb.join("pack/sub/game.gba").is_file());

    // Failed cross-volume move leaves both source and existing destination intact with zero temp files.
    fs::create_dir_all(tf2.join("broken")).unwrap();
    fs::write(tf2.join("broken/a.sav"), b"a").unwrap();
    fs::write(tf2.join("broken/b.sav"), b"b").unwrap();
    fs::set_permissions(tf2.join("broken/b.sav"), fs::Permissions::from_mode(0o000)).unwrap();
    if fs::File::open(tf2.join("broken/b.sav")).is_err() {
        assert!(call(
            &files,
            &backend,
            "fs.external.move",
            &json!({ "volume": "tf2", "to_volume": "home", "from": "broken", "to": "notes.txt", "overwrite": true }),
        )
        .is_err());
        assert_eq!(fs::read(home.join("notes.txt")).unwrap(), b"hello home");
        assert!(tf2.join("broken/a.sav").is_file());
        assert!(!fs::read_dir(&home).unwrap().any(|e| e.unwrap().file_name().to_string_lossy().contains(".gizlet-")));
    }
    fs::set_permissions(tf2.join("broken/b.sav"), fs::Permissions::from_mode(0o644)).unwrap();

    // Strict parameter validation.
    assert_eq!(
        code_of(call(&files, &backend, "fs.external.copy", &json!({ "volume": "tf2", "to_volume": 123, "from": "keep.gba", "to": "x" }))),
        code::INVALID_PARAMS
    );
    assert_eq!(
        code_of(call(&files, &backend, "fs.external.copy", &json!({ "from_volume": "tf2", "volume": "tf2", "from": "keep.gba", "to": "x" }))),
        code::INVALID_PARAMS
    );
    assert_eq!(
        code_of(call(&files, &backend, "fs.external.copy", &json!({ "volume": "tf2", "to_volume": "missing", "from": "keep.gba", "to": "x" }))),
        code::NOT_FOUND
    );

    // Zero journal records left after completed and rolled-back operations.
    let records = fs::read_dir(&staging)
        .unwrap()
        .filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().starts_with("work-"))
        .count();
    assert_eq!(records, 0);

    let _ = fs::remove_dir_all(root);
}

#[test]
fn cross_volume_move_retains_concurrently_replaced_or_mutated_sources() {
    let root = temp("cross-volume-race");
    let tf2 = root.join("tf2");
    let home = root.join("home");
    for dir in [&tf2, &home] {
        fs::create_dir_all(dir).unwrap();
    }
    let backend = Mock::new(
        apps(),
        vec![Volume::new("tf2", tf2.clone()), Volume::new("home", home.clone())],
        home.clone(),
        root.join("profile/apps"),
    );
    let files = ctx(&root, Mode::App, false, &[Permission::FsExternal]);

    // 1. Source regular file atomically replaced before removal: replacement is kept, move reports busy.
    fs::write(tf2.join("save.bin"), b"OLD-VERSION").unwrap();
    let tf2_clone = tf2.clone();
    super::files::on_before_move_remove(move || {
        fs::write(tf2_clone.join("save.new"), b"NEW-REPLACEMENT").unwrap();
        fs::rename(tf2_clone.join("save.new"), tf2_clone.join("save.bin")).unwrap();
    });
    assert_eq!(
        code_of(call(
            &files,
            &backend,
            "fs.external.move",
            &json!({ "volume": "tf2", "to_volume": "home", "from": "save.bin", "to": "save.bin" }),
        )),
        code::BUSY
    );
    assert_eq!(fs::read(home.join("save.bin")).unwrap(), b"OLD-VERSION");
    assert_eq!(fs::read(tf2.join("save.bin")).unwrap(), b"NEW-REPLACEMENT");

    // 2. Source folder replaced by a different folder before removal: replacement tree is untouched.
    fs::create_dir_all(tf2.join("pack")).unwrap();
    fs::write(tf2.join("pack/a.rom"), b"OLD-ROM").unwrap();
    let tf2_clone = tf2.clone();
    super::files::on_before_move_remove(move || {
        fs::rename(tf2_clone.join("pack"), tf2_clone.join("pack-old")).unwrap();
        fs::create_dir_all(tf2_clone.join("pack")).unwrap();
        fs::write(tf2_clone.join("pack/fresh.rom"), b"FRESH-ROM").unwrap();
    });
    assert_eq!(
        code_of(call(
            &files,
            &backend,
            "fs.external.move",
            &json!({ "volume": "tf2", "to_volume": "home", "from": "pack", "to": "pack" }),
        )),
        code::BUSY
    );
    assert_eq!(fs::read(home.join("pack/a.rom")).unwrap(), b"OLD-ROM");
    assert_eq!(fs::read(tf2.join("pack/fresh.rom")).unwrap(), b"FRESH-ROM");

    // 3. New file added inside source folder before removal: copied file is pruned, uncopied new file is kept.
    fs::create_dir_all(tf2.join("album/sub")).unwrap();
    fs::write(tf2.join("album/sub/one.txt"), b"ONE").unwrap();
    let tf2_clone = tf2.clone();
    super::files::on_before_move_remove(move || {
        fs::write(tf2_clone.join("album/sub/two.txt"), b"TWO-LATE").unwrap();
    });
    assert_eq!(
        code_of(call(
            &files,
            &backend,
            "fs.external.move",
            &json!({ "volume": "tf2", "to_volume": "home", "from": "album", "to": "album" }),
        )),
        code::BUSY
    );
    assert_eq!(fs::read(home.join("album/sub/one.txt")).unwrap(), b"ONE");
    assert!(!home.join("album/sub/two.txt").exists());
    assert!(!tf2.join("album/sub/one.txt").exists(), "copied file was pruned");
    assert_eq!(fs::read(tf2.join("album/sub/two.txt")).unwrap(), b"TWO-LATE", "uncopied file was retained");

    // 4. Non-persistent-inode (FAT32/exFAT) source: a descendant file replaced with different
    //    content of the exact same size and preserved mtime is caught by SHA-256 and retained,
    //    while an unchanged sibling is pruned and a clean non-persistent move succeeds whole.
    {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::MetadataExt;
        let _fat_guard = super::files::force_non_persistent_ino();

        fs::create_dir_all(tf2.join("fat-clean/sub")).unwrap();
        fs::write(tf2.join("fat-clean/sub/rom.gb"), b"GB-ROM").unwrap();
        ok(call(
            &files,
            &backend,
            "fs.external.move",
            &json!({ "volume": "tf2", "to_volume": "home", "from": "fat-clean", "to": "fat-clean" }),
        ));
        assert_eq!(fs::read(home.join("fat-clean/sub/rom.gb")).unwrap(), b"GB-ROM");
        assert!(!tf2.join("fat-clean").exists());

        fs::create_dir_all(tf2.join("fat-race/sub")).unwrap();
        let target = tf2.join("fat-race/sub/save.bin");
        fs::write(&target, b"OLD1").unwrap();
        fs::write(tf2.join("fat-race/sub/same.bin"), b"SAME").unwrap();
        let orig_meta = fs::metadata(&target).unwrap();
        let orig_mtime = libc::timespec { tv_sec: orig_meta.mtime(), tv_nsec: orig_meta.mtime_nsec() };
        let race_dir = tf2.join("fat-race/sub");
        super::files::on_before_move_remove(move || {
            let tmp = race_dir.join("save.new");
            let dst = race_dir.join("save.bin");
            fs::write(&tmp, b"NEW2").unwrap();
            let c_tmp = std::ffi::CString::new(tmp.as_os_str().as_bytes()).unwrap();
            let times = [orig_mtime, orig_mtime];
            assert_eq!(unsafe { libc::utimensat(libc::AT_FDCWD, c_tmp.as_ptr(), times.as_ptr(), 0) }, 0);
            fs::rename(&tmp, &dst).unwrap();
        });
        assert_eq!(
            code_of(call(
                &files,
                &backend,
                "fs.external.move",
                &json!({ "volume": "tf2", "to_volume": "home", "from": "fat-race", "to": "fat-race" }),
            )),
            code::BUSY
        );
        assert_eq!(fs::read(home.join("fat-race/sub/save.bin")).unwrap(), b"OLD1");
        assert_eq!(fs::read(home.join("fat-race/sub/same.bin")).unwrap(), b"SAME");
        assert!(!tf2.join("fat-race/sub/same.bin").exists(), "verified identical file was pruned");
        assert_eq!(
            fs::read(tf2.join("fat-race/sub/save.bin")).unwrap(),
            b"NEW2",
            "same-size same-mtime replacement on FAT/exFAT was retained"
        );
    }

    let _ = fs::remove_dir_all(root);
}

#[test]
fn host_broker_drop_wakes_watcher_without_waiting_for_tick() {
    let root = temp("fast-drop");
    let run = root.join("run");
    fs::create_dir_all(&run).unwrap();
    let paths = Paths::under(&run);
    let uid = unsafe { libc::getuid() };
    let quiet = ctx(&root, Mode::App, false, &[]);
    let broker = HostBroker::start_in(&root.join("host"), quiet, Arc::new(mock(&root)), uid, paths, Box::new(|| {})).unwrap();
    // Let the watcher enter its Condvar wait cleanly before dropping.
    std::thread::sleep(Duration::from_millis(15));
    let started = Instant::now();
    drop(broker);
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_millis(100), "HostBroker::drop stalled for {elapsed:?} (TICK is {TICK:?})");
    let _ = fs::remove_dir_all(root);
}
