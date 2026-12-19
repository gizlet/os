//! Retained off-screen visual gate capture for the 640×480 (ZOOM = 1.5) launcher redesign.
//!
//! Spawns `gizlet-launcher` with `GIZLET_HIDDEN=1`, `GIZLET_WINDOW=640x480`,
//! `GIZLET_FAKE_DEVICES=1`, a synthetic local prefix (10 apps across 3 platforms,
//! 1 service, 2 runtimes), and an in-process mock Store HTTP server via `GIZLET_MIRROR`.
//!
//! Run manually on a machine with a display/GPU and Gizlet Sans + Phosphor fonts:
//! ```sh
//! LAUNCHER_GATE_PNG_DIR=/path/to/shots \
//! LAUNCHER_GATE_PREFIX=/path/to/prefix \
//! GIZLET_FONT_DIR="/Users/idy/Library/Application Support/Gizlet/device/packages/apps/io.gizlet.rustcraft/fonts" \
//! cargo test --test launcher_gates -- --ignored --nocapture
//! ```

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

fn write_text(path: &Path, body: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dir");
    }
    fs::write(path, body).expect("write fixture file");
}

fn write_all_profile_settings(prefix: &Path, lang: &str, theme: &str) {
    let body = format!("language = {lang}\ntheme = {theme}\nbgm_on = false\nui_sounds = false\n");
    let profiles_dir = prefix.join("profiles");
    if let Ok(rd) = fs::read_dir(&profiles_dir) {
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_dir() && p.join("profile.ini").is_file() {
                write_text(&p.join("launcher/settings.ini"), &body);
            }
        }
    }
}

fn populate_prefix(prefix: &Path) {
    let _ = fs::remove_dir_all(prefix);
    fs::create_dir_all(prefix).expect("create prefix");
    let target = gizlet_launcher::apps::device_target();
    let lib = gizlet_launcher::apps::Library::new(prefix.to_path_buf());

    // 2 installed runtimes: retroarch (used + has update) & love (unused).
    let ra_dir = lib.runtimes_dir().join("io.gizlet.runtime-retroarch");
    write_text(
        &ra_dir.join("manifest.json"),
        &format!(
            r##"{{"schema":3,"kind":"runtime","id":"io.gizlet.runtime-retroarch","name":"RetroArch","names":{{"zh-CN":"RetroArch 运行时"}},"description":"Multi-system retro emulator core bundle","descriptions":{{"zh-CN":"多机种复古模拟器共享核心集合"}},"version":"1.19.1","runtime":1,"target":"{target}","tier":"lite","entry":"bin/ra","rootfs":"retroarch.sqfs","mount_names":["retroarch"]}}"##
        ),
    );
    fs::write(ra_dir.join("retroarch.sqfs"), vec![0u8; 256 * 1024]).expect("write ra payload");
    write_text(
        &lib.runtime_origin_path("io.gizlet.runtime-retroarch"),
        r#"{"repo":"github.com/gizlet/runtime-retroarch","version":"1.19.1","tag":"v1.19.1","sha256":"0000000000000000000000000000000000000000000000000000000000000000","channel":"stable"}"#,
    );

    let love_dir = lib.runtimes_dir().join("io.gizlet.runtime-love");
    write_text(
        &love_dir.join("manifest.json"),
        &format!(
            r##"{{"schema":3,"kind":"runtime","id":"io.gizlet.runtime-love","name":"LÖVE 2D","names":{{"zh-CN":"LÖVE 2D 运行时"}},"description":"Lightweight Lua 2D game engine runtime","descriptions":{{"zh-CN":"LÖVE 2D 轻量级 Lua 游戏引擎"}},"version":"11.5.0","runtime":1,"target":"{target}","tier":"lite","entry":"bin/love","rootfs":"love.sqfs","mount_names":["love"]}}"##
        ),
    );
    fs::write(love_dir.join("love.sqfs"), vec![0u8; 128 * 1024]).expect("write love payload");
    write_text(
        &lib.runtime_origin_path("io.gizlet.runtime-love"),
        r#"{"repo":"github.com/gizlet/runtime-love","version":"11.5.0","tag":"v11.5.0","sha256":"0000000000000000000000000000000000000000000000000000000000000000","channel":"stable"}"#,
    );

    // 10 installed apps across 3 platforms (native, nes, gba).
    let apps = [
        ("dev.example.star", "星际漂流", "Star Drift", "native", "game", "#2f8fe0", "1.0.0", "星系弹幕射击冒险", Some("github.com/gizlet/runtime-retroarch")),
        ("dev.example.notes", "掌中笔记", "Pocket Notes", "native", "app", "#2fae78", "0.4.2", "离线 Markdown 速记", None),
        ("dev.example.craft", "像素工坊", "Pixel Craft", "native", "game", "#e5822b", "1.3.0", "复古像素建造沙盒", None),
        ("dev.example.reader", "微光阅读", "Lumen Reader", "native", "app", "#16a2a0", "2.1.0", "简洁电子书阅读器", None),
        ("dev.example.nes1", "赤影传说", "Shadow NES", "nes", "game", "#d9484d", "1.0.0", "经典横版动作关卡", Some("github.com/gizlet/runtime-retroarch")),
        ("dev.example.nes2", "星火战机", "Spark NES", "nes", "game", "#b83b5e", "1.0.0", "8-bit 纵版飞行射击", Some("github.com/gizlet/runtime-retroarch")),
        ("dev.example.nes3", "迷宫骑士", "Maze Knight", "nes", "game", "#d48824", "1.0.0", "复古地牢解谜探索", Some("github.com/gizlet/runtime-retroarch")),
        ("dev.example.gba1", "风之轨迹", "Wind Trail", "gba", "game", "#5b5fe0", "1.1.0", "回合制奇幻角色扮演", Some("github.com/gizlet/runtime-retroarch")),
        ("dev.example.gba2", "极速漂移", "Turbo GBA", "gba", "game", "#4b42c9", "1.2.0", "霓虹赛道掌机竞速", Some("github.com/gizlet/runtime-retroarch")),
        ("dev.example.gba3", "碧蓝物语", "Azure Tale", "gba", "game", "#346fd6", "1.0.0", "海岛农场模拟经营", Some("github.com/gizlet/runtime-retroarch")),
    ];
    for (id, zh, en, plat, cat, color, ver, desc, runner) in apps {
        let dir = prefix.join("device/packages/apps").join(id);
        let extra = match runner {
            Some(r) => format!(r#","runner":"{r}","payload":"game.sqfs","entry":"game.rom""#),
            None => r#","entry":"bin/app""#.to_string(),
        };
        let manifest = format!(
            r##"{{"schema":3,"kind":"app","id":"{id}","name":"{en}","names":{{"zh-CN":"{zh}"}},"description":"{en} description","descriptions":{{"zh-CN":"{desc}"}},"category":"{cat}","platform":"{plat}","color":"{color}","version":"{ver}","runtime":1,"target":"{target}","tier":"lite"{extra}}}"##
        );
        write_text(&dir.join("manifest.json"), &manifest);
        if runner.is_some() {
            fs::write(dir.join("game.sqfs"), b"sqsh").expect("write game payload");
        }
    }

    // 1 installed service.
    let manifest_svc = format!(
        r##"{{"schema":3,"kind":"service","id":"io.gizlet.syncthing","name":"Syncthing","names":{{"zh-CN":"存档同步"}},"description":"LAN bidirectional save sync","descriptions":{{"zh-CN":"局域网双向存档同步"}},"color":"#1ca3d8","version":"1.28.0","runtime":1,"target":"{target}","tier":"lite","entry":"bin/syncthing"}}"##
    );
    write_text(&prefix.join("device/packages/services/io.gizlet.syncthing/manifest.json"), &manifest_svc);

    // Store origins so update check recognizes dev.example.star + tags.
    let origins = r#"{
        "dev.example.star": {"repo":"github.com/gizlet/star-drift","category":"game","platform":"native","tags":["action","shooter"],"version":"1.0.0","tag":"v1.0.0","sha256":"0000000000000000000000000000000000000000000000000000000000000000","channel":"stable"},
        "dev.example.notes": {"repo":"github.com/gizlet/pocket-notes","category":"app","platform":"native","tags":["productivity"],"version":"0.4.2","tag":"v0.4.2","sha256":"0000000000000000000000000000000000000000000000000000000000000000","channel":"stable"},
        "dev.example.craft": {"repo":"github.com/gizlet/pixel-craft","category":"game","platform":"native","tags":["simulation","arcade"],"version":"1.3.0","tag":"v1.3.0","sha256":"0000000000000000000000000000000000000000000000000000000000000000","channel":"stable"},
        "dev.example.nes1": {"repo":"github.com/gizlet/shadow-nes","category":"game","platform":"nes","tags":["action","platformer"],"version":"1.0.0","tag":"v1.0.0","sha256":"0000000000000000000000000000000000000000000000000000000000000000","channel":"stable"},
        "dev.example.gba1": {"repo":"github.com/gizlet/wind-trail","category":"game","platform":"gba","tags":["rpg","adventure"],"version":"1.1.0","tag":"v1.1.0","sha256":"0000000000000000000000000000000000000000000000000000000000000000","channel":"stable"}
    }"#;
    write_text(&prefix.join("device/store/origins.json"), origins);

    assert_eq!(lib.scan().len(), 10, "all 10 fixture apps must load");
    assert_eq!(lib.runtimes().len(), 2, "both fixture runtimes must load");
}

fn store_fixtures(target: &str) -> (String, String, String, String, String) {
    let featured = r#"{
        "hero": [],
        "sections": [],
        "platform_awesome_counts": {
            "native": 5, "service": 2, "port": 1, "portmaster": 2,
            "nes": 6, "snes": 2, "gb": 1, "gba": 4,
            "pce": 0, "wswan": 0, "psp": 1, "dc": 0, "naomi": 0, "atomiswave": 0
        }
    }"#
    .to_string();

    let gizlets = r##"{"gizlets":[
        {"repo":"github.com/gizlet/star-drift","id":"dev.example.star","name":"Star Drift","names":{"zh-CN":"星际漂流"},"description":"Twin-stick arcade shooter","descriptions":{"zh-CN":"星系弹幕射击冒险，支持双摇杆与震动"},"kind":"app","category":"game","tags":["action","shooter"],"color":"#2f8fe0","version":"2.0.0","downloads":12840,"fame":980,"awesome":true,"marks":["scanned"]},
        {"repo":"github.com/gizlet/celeste-port","id":"dev.example.peak","name":"Snow Peak","names":{"zh-CN":"雪峰攀登"},"description":"Precision pixel platformer","descriptions":{"zh-CN":"手绘像素风精准平台跳跃"},"kind":"app","category":"game","tags":["platformer","adventure"],"color":"#8a62e8","version":"1.4.0","downloads":9420,"fame":820,"awesome":true,"marks":["scanned"]},
        {"repo":"github.com/gizlet/cyber-beat","id":"dev.example.beat","name":"Cyber Beat","names":{"zh-CN":"霓虹节拍"},"description":"60 FPS synth rhythm action","descriptions":{"zh-CN":"60 帧电子音乐节奏动作游戏"},"kind":"app","category":"game","tags":["arcade","action"],"color":"#e5822b","version":"1.1.2","downloads":18310,"fame":710,"awesome":true,"marks":["scanned"]},
        {"repo":"github.com/gizlet/dungeon-echo","id":"dev.example.echo","name":"Dungeon Echo","names":{"zh-CN":"回声地牢"},"description":"Turn-based roguelike tactics","descriptions":{"zh-CN":"随机地牢回合制策略冒险"},"kind":"app","category":"game","tags":["rpg","strategy"],"color":"#d64045","version":"0.9.5","downloads":5120,"fame":540,"awesome":true,"marks":[]},
        {"repo":"github.com/gizlet/pocket-synth","id":"dev.example.synth","name":"Pocket Synth","names":{"zh-CN":"口袋合成器"},"description":"4-track chiptune composer","descriptions":{"zh-CN":"随时随地编写 4 轨芯片音乐"},"kind":"app","category":"app","tags":["media","utility"],"color":"#16a2a0","version":"1.0.3","downloads":3890,"fame":420,"awesome":true,"marks":[]},
        {"repo":"github.com/gizlet/garden-zen","id":"dev.example.zen","name":"Zen Garden","names":{"zh-CN":"禅意小院"},"description":"Cozy pixel garden sim","descriptions":{"zh-CN":"治愈系像素庭院模拟"},"kind":"app","category":"game","tags":["casual","simulation"],"color":"#2fae78","version":"1.2.0","downloads":2640,"fame":310,"awesome":true,"marks":[]},
        {"repo":"github.com/gizlet/pocket-notes","id":"dev.example.notes","name":"Pocket Notes","names":{"zh-CN":"掌中笔记"},"description":"Offline Markdown scratchpad","descriptions":{"zh-CN":"简洁的离线 Markdown 记事本"},"kind":"app","category":"app","tags":["productivity"],"color":"#346fd6","version":"0.4.2","downloads":1980,"fame":210,"awesome":true,"marks":[]}
    ],"next_cursor":null}"##
        .to_string();

    let gizlets_dl = r##"{"gizlets":[
        {"repo":"github.com/gizlet/cyber-beat","id":"dev.example.beat","name":"Cyber Beat","names":{"zh-CN":"霓虹节拍"},"description":"Weekly #1 downloads","descriptions":{"zh-CN":"本周下载榜冠军 · 60 帧节奏动作"},"kind":"app","category":"game","tags":["arcade","action"],"color":"#e5822b","version":"1.1.2","downloads":18310,"fame":710,"awesome":true,"marks":["scanned"]},
        {"repo":"github.com/gizlet/star-drift","id":"dev.example.star","name":"Star Drift","names":{"zh-CN":"星际漂流"},"description":"Twin-stick arcade shooter","descriptions":{"zh-CN":"星系弹幕射击冒险"},"kind":"app","category":"game","tags":["action","shooter"],"color":"#2f8fe0","version":"2.0.0","downloads":12840,"fame":980,"awesome":true,"marks":["scanned"]},
        {"repo":"github.com/gizlet/celeste-port","id":"dev.example.peak","name":"Snow Peak","names":{"zh-CN":"雪峰攀登"},"description":"Precision pixel platformer","descriptions":{"zh-CN":"手绘像素风精准平台跳跃"},"kind":"app","category":"game","tags":["platformer","adventure"],"color":"#8a62e8","version":"1.4.0","downloads":9420,"fame":820,"awesome":true,"marks":["scanned"]},
        {"repo":"github.com/gizlet/pocket-synth","id":"dev.example.synth","name":"Pocket Synth","names":{"zh-CN":"口袋合成器"},"description":"4-track chiptune composer","descriptions":{"zh-CN":"随时随地编写 4 轨芯片音乐"},"kind":"app","category":"app","tags":["media","utility"],"color":"#16a2a0","version":"1.0.3","downloads":3890,"fame":420,"awesome":true,"marks":[]},
        {"repo":"github.com/gizlet/garden-zen","id":"dev.example.zen","name":"Zen Garden","names":{"zh-CN":"禅意小院"},"description":"Cozy pixel garden sim","descriptions":{"zh-CN":"治愈系像素庭院模拟"},"kind":"app","category":"game","tags":["casual","simulation"],"color":"#2fae78","version":"1.2.0","downloads":2640,"fame":310,"awesome":true,"marks":[]}
    ],"next_cursor":null}"##
        .to_string();

    let runtimes = format!(
        r#"{{"runtimes":[
            {{"repo":"github.com/gizlet/runtime-retroarch","id":"io.gizlet.runtime-retroarch","name":"RetroArch","names":{{"zh-CN":"RetroArch 运行时"}},"description":"Multi-system retro emulator core bundle","descriptions":{{"zh-CN":"多机种复古模拟器共享核心集合"}},"version":"1.20.0","tag":"v1.20.0","package":{{"file":"ra.gzl","target":"{target}","tier":"lite","size":48234496}}}},
            {{"repo":"github.com/gizlet/runtime-ppsspp","id":"io.gizlet.runtime-ppsspp","name":"PPSSPP","names":{{"zh-CN":"PPSSPP 运行时"}},"description":"Shared PPSSPP 2.0 runtime for PSP","descriptions":{{"zh-CN":"适用于 PSP 游戏与自制程序的共享运行时"}},"version":"2.0.1","tag":"v2.0.1","package":{{"file":"ppsspp.gzl","target":"{target}","tier":"lite","size":30828134}}}},
            {{"repo":"github.com/gizlet/runtime-godot4","id":"io.gizlet.runtime-godot4","name":"Godot 4","names":{{"zh-CN":"Godot 4 运行时"}},"description":"Godot 4.x shared export template","descriptions":{{"zh-CN":"Godot 4.x 独立游戏共享导出模板"}},"version":"4.4.0","tag":"v4.4.0","package":{{"file":"godot4.gzl","target":"{target}","tier":"lite","size":39845888}}}},
            {{"repo":"github.com/gizlet/runtime-box64","id":"io.gizlet.runtime-box64","name":"Box64","names":{{"zh-CN":"Box64 运行时"}},"description":"x86_64 userspace translator","descriptions":{{"zh-CN":"x86_64 转译运行时，复用系统 Mesa"}},"version":"0.4.4","tag":"v0.4.4","package":{{"file":"box64.gzl","target":"{target}","tier":"lite","size":23173529}}}},
            {{"repo":"github.com/gizlet/runtime-love","id":"io.gizlet.runtime-love","name":"LÖVE 2D","names":{{"zh-CN":"LÖVE 2D 运行时"}},"description":"Lightweight Lua 2D game engine","descriptions":{{"zh-CN":"轻量级 Lua 2D 游戏引擎运行时"}},"version":"11.5.0","tag":"v11.5.0","package":{{"file":"love.gzl","target":"{target}","tier":"lite","size":12582912}}}}
        ]}}"#
    );

    let updates = format!(
        r##"{{"gizlets":[
        {{"repo":"github.com/gizlet/star-drift","id":"dev.example.star","installed":"1.0.0","status":"update","version":"2.0.0","tag":"v2.0.0","kind":"app","category":"game","platform":"native","name":"Star Drift","names":{{"zh-CN":"星际漂流"}},"color":"#2f8fe0","package":{{"file":"star-drift.gzl","target":"{target}","tier":"lite","size":12582912}}}},
        {{"repo":"github.com/gizlet/runtime-retroarch","id":"io.gizlet.runtime-retroarch","installed":"1.19.1","status":"update","version":"1.20.0","tag":"v1.20.0","kind":"runtime","name":"RetroArch","names":{{"zh-CN":"RetroArch 运行时"}},"package":{{"file":"ra.gzl","target":"{target}","tier":"lite","size":48234496}}}}
    ]}}"##
    );

    (featured, gizlets, gizlets_dl, runtimes, updates)
}

fn handle_client(mut stream: TcpStream, fixtures: &(String, String, String, String, String)) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let mut raw = Vec::new();
    let mut tmp = [0u8; 4096];
    let mut header_end = None;
    let mut content_len = 0usize;
    loop {
        let n = stream.read(&mut tmp).unwrap_or(0);
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&tmp[..n]);
        if header_end.is_none() {
            if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                header_end = Some(pos + 4);
                let head = String::from_utf8_lossy(&raw[..pos]);
                for line in head.lines().skip(1) {
                    if let Some((k, v)) = line.split_once(':') {
                        if k.trim().eq_ignore_ascii_case("content-length") {
                            content_len = v.trim().parse().unwrap_or(0);
                        }
                    }
                }
            }
        }
        if let Some(end) = header_end {
            if raw.len() >= end + content_len {
                break;
            }
        }
        if raw.len() > 256 * 1024 {
            break;
        }
    }
    if raw.is_empty() {
        return;
    }
    let req = String::from_utf8_lossy(&raw[..header_end.unwrap_or(raw.len())]);
    let first = req.lines().next().unwrap_or("");
    let path = first.split_whitespace().nth(1).unwrap_or("/");
    let body = if path.starts_with("/api/v1/featured") {
        fixtures.0.as_str()
    } else if path.starts_with("/api/v1/gizlets") {
        if path.contains("platform=naomi") || path.contains("platform=pce") {
            r#"{"gizlets":[],"next_cursor":null}"#
        } else if path.contains("sort=downloads") {
            fixtures.2.as_str()
        } else {
            fixtures.1.as_str()
        }
    } else if path.starts_with("/api/v1/runtimes") {
        fixtures.3.as_str()
    } else if path.starts_with("/api/v1/updates") {
        fixtures.4.as_str()
    } else {
        r#"{"ok":true}"#
    };
    let resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    let _ = stream.write_all(resp.as_bytes());
}

fn run_launcher(bin: &str, prefix: &Path, mirror: &str, font_dir: &str, fake_np: &str, script: &str) {
    let status = Command::new(bin)
        .env("GIZLET_HIDDEN", "1")
        .env("GIZLET_WINDOW", "640x480")
        .env("GIZLET_FAKE_DEVICES", "1")
        .env("GIZLET_PREFIX", prefix)
        .env("GIZLET_MIRROR", mirror)
        .env("GIZLET_FONT_DIR", font_dir)
        .env("GIZLET_FAKE_NOW_PLAYING", fake_np)
        .env("GIZLET_SCRIPT", script)
        .status()
        .expect("spawn gizlet-launcher");
    assert!(status.success(), "gizlet-launcher failed with {status} for fake_np={fake_np}");
}

#[test]
#[ignore]
fn capture_launcher_gates_g1_to_g5() {
    let bin = option_env!("CARGO_BIN_EXE_gizlet-launcher")
        .expect("run via `cargo test --test launcher_gates -- --ignored`");
    let out_dir = PathBuf::from(
        std::env::var("LAUNCHER_GATE_PNG_DIR").unwrap_or_else(|_| "target/gate-shots".into()),
    );
    let prefix = PathBuf::from(
        std::env::var("LAUNCHER_GATE_PREFIX").unwrap_or_else(|_| "target/gate-prefix".into()),
    );
    let font_dir = std::env::var("GIZLET_FONT_DIR").unwrap_or_default();
    fs::create_dir_all(&out_dir).expect("create out dir");
    populate_prefix(&prefix);

    let target = gizlet_launcher::apps::device_target();
    let fixtures = Arc::new(store_fixtures(&target));
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock store");
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).expect("nonblocking");
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    let fix_bg = Arc::clone(&fixtures);
    let srv = thread::spawn(move || {
        while !stop_bg.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((s, _)) => handle_client(s, &fix_bg),
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });
    let mirror = format!("http://127.0.0.1:{port}");
    let s = |name: &str| out_dir.join(name).to_string_lossy().into_owned();

    // Bootstrap profile directory via a quick quit, then configure zh-CN + light + silent.
    run_launcher(bin, &prefix, &mirror, &font_dir, "none", "wait 2; quit");
    write_all_profile_settings(&prefix, "zh-cn", "light");

    // G1 + G2 (zh-CN)
    let g12 = format!(
        "wait 40; shot {home}; \
         press select; wait 25; shot {sel}; press b; wait 20; \
         press home; wait 25; shot {fni}; \
         press down; press right; press right; press right; press a; wait 20; shot {fnd}; \
         press a; wait 10; press b; wait 20; \
         press x; wait 25; shot {hf}; press b; wait 20; \
         press r2; wait 25; shot {ha}; \
         press r2; wait 35; shot {hp}; \
         press l2; press l2; wait 20; \
         press y; wait 25; shot {det}; press b; wait 20; \
         press r; wait 25; shot {svc}; \
         press r; press r; press r; wait 25; shot {pwr}; \
         quit",
        home = s("g1-home.png"),
        sel = s("g1-select.png"),
        fni = s("g1-fn-idle.png"),
        fnd = s("g1-fn-dark.png"),
        hf = s("g2-home-filter.png"),
        ha = s("g2-home-all.png"),
        hp = s("g2-home-platforms.png"),
        det = s("g2-detail.png"),
        svc = s("g2-services.png"),
        pwr = s("g2-power.png"),
    );
    run_launcher(bin, &prefix, &mirror, &font_dir, "none", &g12);

    // G3: Store (zh-CN) — Featured, Downloads, Y nav, Platforms 3D picker, X tags, Updates
    write_all_profile_settings(&prefix, "zh-cn", "light");
    let g3 = format!(
        "wait 25; press r; press r; wait 50; shot {sf}; \
         press r2; wait 35; shot {sd}; \
         press y; wait 25; shot {sy}; press b; wait 15; \
         press r2; wait 45; shot {sp}; \
         press r2; wait 30; press x; wait 25; shot {sx}; press b; wait 15; \
         press y; wait 15; press down; press down; press down; press down; press down; press down; press down; press a; wait 40; shot {su}; \
         quit",
        sf = s("g3-store-featured.png"),
        sd = s("g3-store-downloads.png"),
        sy = s("g3-store-y-nav.png"),
        sp = s("g3-store-platforms.png"),
        sx = s("g3-store-x-tags.png"),
        su = s("g3-store-updates.png"),
    );
    run_launcher(bin, &prefix, &mirror, &font_dir, "none", &g3);

    // G4: Settings (zh-CN)
    write_all_profile_settings(&prefix, "zh-cn", "light");
    let g4 = format!(
        "wait 25; press l; press l; wait 30; shot {acc}; \
         press down; press down; wait 15; press a; wait 20; shot {wifi}; \
         press b; wait 10; press down; press down; press down; press down; press down; wait 15; shot {disp}; \
         press down; wait 15; shot {snd}; \
         press r2; wait 15; press down; wait 35; shot {dl}; \
         press down; wait 50; shot {rt}; \
         press a; wait 15; press down; press down; press down; press down; press a; wait 25; shot {rtd}; \
         press b; wait 10; press b; wait 10; press up; press up; wait 20; \
         press home; wait 20; press down; press right; press right; press right; press a; wait 10; press b; wait 20; shot {st_dark}; \
         quit",
        acc = s("g4-set-account.png"),
        wifi = s("g4-set-wifi-right.png"),
        disp = s("g4-set-display.png"),
        snd = s("g4-set-sound.png"),
        dl = s("g4-set-downloads.png"),
        rt = s("g4-set-runtimes.png"),
        rtd = s("g4-set-runtime-detail.png"),
        st_dark = s("g4-set-storage-dark.png"),
    );
    run_launcher(bin, &prefix, &mirror, &font_dir, "none", &g4);

    // G5a: Now Playing single_track (zh-CN, light then dark)
    write_all_profile_settings(&prefix, "zh-cn", "light");
    let g5a = format!(
        "wait 30; press select; wait 25; shot {sel6}; press b; wait 15; \
         press home; wait 25; shot {fnm}; press b; wait 15; \
         press r; wait 25; shot {npt}; \
         press select; wait 25; shot {nps}; press b; wait 15; \
         press home; wait 15; press down; press right; press right; press right; press a; wait 10; press b; wait 25; shot {npd}; \
         quit",
        sel6 = s("g5-select-6.png"),
        fnm = s("g5-fn-music.png"),
        npt = s("g5-np-track.png"),
        nps = s("g5-np-select.png"),
        npd = s("g5-np-dark.png"),
    );
    run_launcher(bin, &prefix, &mirror, &font_dir, "single_track", &g5a);

    // G5b: Now Playing single_live (zh-CN, light)
    write_all_profile_settings(&prefix, "zh-cn", "light");
    let g5b = format!(
        "wait 30; press r; wait 25; shot {npl}; quit",
        npl = s("g5-np-live.png"),
    );
    run_launcher(bin, &prefix, &mirror, &font_dir, "single_live", &g5b);

    // English sanity pass: verify filter drawers & 6-item Select nav never clip.
    write_all_profile_settings(&prefix, "en", "light");
    let en = format!(
        "wait 25; press x; wait 25; shot {ehf}; press b; wait 15; \
         press select; wait 25; shot {esel}; press b; wait 15; \
         press r; press r; press r; wait 35; press x; wait 25; shot {esf}; \
         quit",
        ehf = s("en-home-filter.png"),
        esel = s("en-select-6.png"),
        esf = s("en-store-x-tags.png"),
    );
    run_launcher(bin, &prefix, &mirror, &font_dir, "single_track", &en);

    stop.store(true, Ordering::Relaxed);
    let _ = srv.join();

    for expected in [
        "g1-home.png", "g1-select.png", "g1-fn-idle.png", "g1-fn-dark.png",
        "g2-home-filter.png", "g2-home-all.png", "g2-home-platforms.png", "g2-services.png", "g2-power.png", "g2-detail.png",
        "g3-store-featured.png", "g3-store-downloads.png", "g3-store-y-nav.png", "g3-store-platforms.png", "g3-store-x-tags.png", "g3-store-updates.png",
        "g4-set-account.png", "g4-set-wifi-right.png", "g4-set-display.png", "g4-set-sound.png", "g4-set-downloads.png", "g4-set-runtimes.png", "g4-set-runtime-detail.png", "g4-set-storage-dark.png",
        "g5-select-6.png", "g5-fn-music.png", "g5-np-track.png", "g5-np-live.png", "g5-np-select.png", "g5-np-dark.png",
        "en-home-filter.png", "en-select-6.png", "en-store-x-tags.png",
    ] {
        let p = out_dir.join(expected);
        let meta = fs::metadata(&p).unwrap_or_else(|e| panic!("missing {expected}: {e}"));
        assert!(meta.len() > 1000, "{expected} unexpectedly tiny ({} bytes)", meta.len());
    }
}
