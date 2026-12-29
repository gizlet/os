//! Off-screen captures for the launcher on 4:3, square, intermediate and wide screens.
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

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xedb8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in data {
        a = (a + u32::from(byte)) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

fn push_png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], payload: &[u8]) {
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(kind);
    out.extend_from_slice(payload);
    let crc = crc32(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

fn encode_rgba_png(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    let row_bytes = (w as usize) * 4;
    let mut raw = Vec::with_capacity((row_bytes + 1) * h as usize);
    for y in 0..h as usize {
        raw.push(0);
        raw.extend_from_slice(&rgba[y * row_bytes..(y + 1) * row_bytes]);
    }
    let mut zlib = vec![0x78, 0x01];
    let mut offset = 0usize;
    while offset < raw.len() {
        let len = (raw.len() - offset).min(65535);
        let last = u8::from(offset + len >= raw.len());
        zlib.push(last);
        zlib.extend_from_slice(&(len as u16).to_le_bytes());
        zlib.extend_from_slice(&(!(len as u16)).to_le_bytes());
        zlib.extend_from_slice(&raw[offset..offset + len]);
        offset += len;
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut png = vec![137, 80, 78, 71, 13, 10, 26, 10];
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    push_png_chunk(&mut png, b"IHDR", &ihdr);
    push_png_chunk(&mut png, b"IDAT", &zlib);
    push_png_chunk(&mut png, b"IEND", &[]);
    png
}

/// Full-bleed 128×128 opaque PNG whose bright color & corner accents reach all 4 edges.
fn make_full_bleed_icon(bg: [u8; 3], accent: [u8; 3]) -> Vec<u8> {
    let s = 128usize;
    let mut px = vec![0u8; s * s * 4];
    for y in 0..s {
        for x in 0..s {
            let i = (y * s + x) * 4;
            let t = y as f32 / s as f32;
            let mut c = [
                (bg[0] as f32 * (1.0 - 0.25 * t)) as u8,
                (bg[1] as f32 * (1.0 - 0.25 * t)) as u8,
                (bg[2] as f32 * (1.0 - 0.25 * t)) as u8,
            ];
            let dx = x as f32 - 63.5;
            let dy = y as f32 - 63.5;
            let r = (dx * dx + dy * dy).sqrt();
            // Corner framing band + centered medallion so any corner clipping is immediately obvious.
            if x < 12 || x >= s - 12 || y < 12 || y >= s - 12 {
                c = accent;
            } else if r < 34.0 {
                c = [255, 255, 255];
            } else if r < 42.0 {
                c = accent;
            }
            px[i..i + 4].copy_from_slice(&[c[0], c[1], c[2], 255]);
        }
    }
    encode_rgba_png(s as u32, s as u32, &px)
}

/// 128×128 RGBA PNG with a 100% transparent outer border (`a = 0`) around a circular emblem.
fn make_transparent_margin_icon(accent: [u8; 3]) -> Vec<u8> {
    let s = 128usize;
    let mut px = vec![0u8; s * s * 4];
    for y in 0..s {
        for x in 0..s {
            let i = (y * s + x) * 4;
            let dx = x as f32 - 63.5;
            let dy = y as f32 - 63.5;
            let r = (dx * dx + dy * dy).sqrt();
            if r <= 44.0 {
                let a = ((44.0 - r).min(1.5) / 1.5 * 255.0).round() as u8;
                let c = if r < 20.0 { [255, 255, 255] } else { accent };
                px[i..i + 4].copy_from_slice(&[c[0], c[1], c[2], a]);
            }
        }
    }
    encode_rgba_png(s as u32, s as u32, &px)
}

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
    let icon_palettes: [([u8; 3], [u8; 3]); 10] = [
        ([47, 143, 224], [255, 206, 86]),
        ([47, 174, 120], [180, 245, 210]),
        ([229, 130, 43], [255, 232, 160]),
        ([22, 162, 160], [160, 240, 238]),
        ([217, 72, 77], [255, 192, 195]),
        ([184, 59, 94], [255, 185, 205]),
        ([212, 136, 36], [255, 225, 150]),
        ([91, 95, 224], [198, 202, 255]),
        ([75, 66, 201], [190, 185, 255]),
        ([52, 111, 214], [180, 212, 255]),
    ];
    for (idx, (id, zh, en, plat, cat, color, ver, desc, runner)) in apps.into_iter().enumerate() {
        let dir = prefix.join("device/packages/apps").join(id);
        let extra = match runner {
            Some(r) => format!(r#","runner":"{r}","payload":"game.sqfs","entry":"game.rom""#),
            None => r#","entry":"bin/app""#.to_string(),
        };
        let manifest = format!(
            r##"{{"schema":3,"kind":"app","id":"{id}","name":"{en}","names":{{"zh-CN":"{zh}"}},"description":"{en} description","descriptions":{{"zh-CN":"{desc}"}},"category":"{cat}","platform":"{plat}","color":"{color}","icon":"icon.png","version":"{ver}","runtime":1,"target":"{target}","tier":"lite"{extra}}}"##
        );
        write_text(&dir.join("manifest.json"), &manifest);
        let (bg, acc) = icon_palettes[idx];
        let icon_png = if idx == 1 || idx == 8 {
            make_transparent_margin_icon(bg)
        } else {
            make_full_bleed_icon(bg, acc)
        };
        fs::write(dir.join("icon.png"), icon_png).expect("write app icon");
        if runner.is_some() {
            fs::write(dir.join("game.sqfs"), b"sqsh").expect("write game payload");
        }
    }

    // 1 installed service.
    let svc_dir = prefix.join("device/packages/services/io.gizlet.syncthing");
    let manifest_svc = format!(
        r##"{{"schema":3,"kind":"service","id":"io.gizlet.syncthing","name":"Syncthing","names":{{"zh-CN":"存档同步"}},"description":"LAN bidirectional save sync","descriptions":{{"zh-CN":"局域网双向存档同步"}},"color":"#1ca3d8","icon":"icon.png","version":"1.28.0","runtime":1,"target":"{target}","tier":"lite","entry":"bin/syncthing"}}"##
    );
    write_text(&svc_dir.join("manifest.json"), &manifest_svc);
    fs::write(svc_dir.join("icon.png"), make_full_bleed_icon([28, 163, 216], [178, 238, 255])).expect("write svc icon");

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

struct StoreFixtures {
    featured: String,
    gizlets: String,
    gizlets_dl: String,
    runtimes: String,
    updates: String,
    icon_full: Vec<u8>,
    icon_alt: Vec<u8>,
    icon_transparent: Vec<u8>,
}

fn store_fixtures(target: &str, base_url: &str) -> StoreFixtures {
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

    let gizlets = format!(
        r##"{{"gizlets":[
        {{"repo":"github.com/gizlet/star-drift","id":"dev.example.star","name":"Star Drift","names":{{"zh-CN":"星际漂流"}},"description":"Twin-stick arcade shooter","descriptions":{{"zh-CN":"星系弹幕射击冒险，支持双摇杆与震动"}},"kind":"app","category":"game","tags":["action","shooter"],"color":"#2f8fe0","device_icon_url":"{base_url}/icons/full.png","version":"2.0.0","downloads":12840,"fame":980,"awesome":true,"marks":["scanned"]}},
        {{"repo":"github.com/gizlet/celeste-port","id":"dev.example.peak","name":"Snow Peak","names":{{"zh-CN":"雪峰攀登"}},"description":"Precision pixel platformer","descriptions":{{"zh-CN":"手绘像素风精准平台跳跃"}},"kind":"app","category":"game","tags":["platformer","adventure"],"color":"#8a62e8","device_icon_url":"{base_url}/icons/transparent.png","version":"1.4.0","downloads":9420,"fame":820,"awesome":true,"marks":["scanned"]}},
        {{"repo":"github.com/gizlet/cyber-beat","id":"dev.example.beat","name":"Cyber Beat","names":{{"zh-CN":"霓虹节拍"}},"description":"60 FPS synth rhythm action","descriptions":{{"zh-CN":"60 帧电子音乐节奏动作游戏"}},"kind":"app","category":"game","tags":["arcade","action"],"color":"#e5822b","device_icon_url":"{base_url}/icons/alt.png","version":"1.1.2","downloads":18310,"fame":710,"awesome":true,"marks":["scanned"]}},
        {{"repo":"github.com/gizlet/dungeon-echo","id":"dev.example.echo","name":"Dungeon Echo","names":{{"zh-CN":"回声地牢"}},"description":"Turn-based roguelike tactics","descriptions":{{"zh-CN":"随机地牢回合制策略冒险"}},"kind":"app","category":"game","tags":["rpg","strategy"],"color":"#d64045","device_icon_url":"{base_url}/icons/full.png","version":"0.9.5","downloads":5120,"fame":540,"awesome":true,"marks":[]}},
        {{"repo":"github.com/gizlet/pocket-synth","id":"dev.example.synth","name":"Pocket Synth","names":{{"zh-CN":"口袋合成器"}},"description":"4-track chiptune composer","descriptions":{{"zh-CN":"随时随地编写 4 轨芯片音乐"}},"kind":"app","category":"app","tags":["media","utility"],"color":"#16a2a0","device_icon_url":"{base_url}/icons/alt.png","version":"1.0.3","downloads":3890,"fame":420,"awesome":true,"marks":[]}},
        {{"repo":"github.com/gizlet/garden-zen","id":"dev.example.zen","name":"Zen Garden","names":{{"zh-CN":"禅意小院"}},"description":"Cozy pixel garden sim","descriptions":{{"zh-CN":"治愈系像素庭院模拟"}},"kind":"app","category":"game","tags":["casual","simulation"],"color":"#2fae78","version":"1.2.0","downloads":2640,"fame":310,"awesome":true,"marks":[]}},
        {{"repo":"github.com/gizlet/pocket-notes","id":"dev.example.notes","name":"Pocket Notes","names":{{"zh-CN":"掌中笔记"}},"description":"Offline Markdown scratchpad","descriptions":{{"zh-CN":"简洁的离线 Markdown 记事本"}},"kind":"app","category":"app","tags":["productivity"],"color":"#346fd6","version":"0.4.2","downloads":1980,"fame":210,"awesome":true,"marks":[]}}
    ],"next_cursor":null}}"##
    );

    let gizlets_dl = format!(
        r##"{{"gizlets":[
        {{"repo":"github.com/gizlet/cyber-beat","id":"dev.example.beat","name":"Cyber Beat","names":{{"zh-CN":"霓虹节拍"}},"description":"Weekly #1 downloads","descriptions":{{"zh-CN":"本周下载榜冠军 · 60 帧节奏动作"}},"kind":"app","category":"game","tags":["arcade","action"],"color":"#e5822b","device_icon_url":"{base_url}/icons/alt.png","version":"1.1.2","downloads":18310,"fame":710,"awesome":true,"marks":["scanned"]}},
        {{"repo":"github.com/gizlet/star-drift","id":"dev.example.star","name":"Star Drift","names":{{"zh-CN":"星际漂流"}},"description":"Twin-stick arcade shooter","descriptions":{{"zh-CN":"星系弹幕射击冒险"}},"kind":"app","category":"game","tags":["action","shooter"],"color":"#2f8fe0","device_icon_url":"{base_url}/icons/full.png","version":"2.0.0","downloads":12840,"fame":980,"awesome":true,"marks":["scanned"]}},
        {{"repo":"github.com/gizlet/celeste-port","id":"dev.example.peak","name":"Snow Peak","names":{{"zh-CN":"雪峰攀登"}},"description":"Precision pixel platformer","descriptions":{{"zh-CN":"手绘像素风精准平台跳跃"}},"kind":"app","category":"game","tags":["platformer","adventure"],"color":"#8a62e8","device_icon_url":"{base_url}/icons/transparent.png","version":"1.4.0","downloads":9420,"fame":820,"awesome":true,"marks":["scanned"]}},
        {{"repo":"github.com/gizlet/pocket-synth","id":"dev.example.synth","name":"Pocket Synth","names":{{"zh-CN":"口袋合成器"}},"description":"4-track chiptune composer","descriptions":{{"zh-CN":"随时随地编写 4 轨芯片音乐"}},"kind":"app","category":"app","tags":["media","utility"],"color":"#16a2a0","version":"1.0.3","downloads":3890,"fame":420,"awesome":true,"marks":[]}},
        {{"repo":"github.com/gizlet/garden-zen","id":"dev.example.zen","name":"Zen Garden","names":{{"zh-CN":"禅意小院"}},"description":"Cozy pixel garden sim","descriptions":{{"zh-CN":"治愈系像素庭院模拟"}},"kind":"app","category":"game","tags":["casual","simulation"],"color":"#2fae78","version":"1.2.0","downloads":2640,"fame":310,"awesome":true,"marks":[]}}
    ],"next_cursor":null}}"##
    );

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
        {{"repo":"github.com/gizlet/star-drift","id":"dev.example.star","installed":"1.0.0","status":"update","version":"2.0.0","tag":"v2.0.0","kind":"app","category":"game","platform":"native","name":"Star Drift","names":{{"zh-CN":"星际漂流"}},"color":"#2f8fe0","device_icon_url":"{base_url}/icons/full.png","package":{{"file":"star-drift.gzl","target":"{target}","tier":"lite","size":12582912}}}},
        {{"repo":"github.com/gizlet/runtime-retroarch","id":"io.gizlet.runtime-retroarch","installed":"1.19.1","status":"update","version":"1.20.0","tag":"v1.20.0","kind":"runtime","name":"RetroArch","names":{{"zh-CN":"RetroArch 运行时"}},"package":{{"file":"ra.gzl","target":"{target}","tier":"lite","size":48234496}}}}
    ]}}"##
    );

    StoreFixtures {
        featured,
        gizlets,
        gizlets_dl,
        runtimes,
        updates,
        icon_full: make_full_bleed_icon([47, 143, 224], [255, 206, 86]),
        icon_alt: make_full_bleed_icon([229, 130, 43], [255, 232, 160]),
        icon_transparent: make_transparent_margin_icon([138, 98, 232]),
    }
}

fn handle_client(
    mut stream: TcpStream,
    fixtures: &StoreFixtures,
    port: u16,
    target: &str,
    stop: &AtomicBool,
) {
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
    if path.starts_with("/download/celeste.gzl") {
        // Stream 42% immediately so progress stabilizes at 42% for G6 screenshots, then hold open.
        let total = 100_000usize;
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n"
        );
        if stream.write_all(head.as_bytes()).is_err() {
            return;
        }
        let chunk = vec![0x55u8; 42_000];
        if stream.write_all(&chunk).is_err() || stream.flush().is_err() {
            return;
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(12);
        while !stop.load(Ordering::Relaxed) && std::time::Instant::now() < deadline {
            thread::sleep(Duration::from_millis(50));
        }
        return;
    }
    let owned: String;
    let (ctype, body): (&str, &[u8]) = if path == "/icons/full.png" {
        ("image/png", &fixtures.icon_full)
    } else if path == "/icons/alt.png" {
        ("image/png", &fixtures.icon_alt)
    } else if path == "/icons/transparent.png" {
        ("image/png", &fixtures.icon_transparent)
    } else if path.starts_with("/api/v1/store/home?") {
        let compat = path.split('&').find_map(|param| param.strip_prefix("compat="));
        owned = serde_json::json!({
            "compat": compat,
            "featured": serde_json::from_str::<serde_json::Value>(&fixtures.gizlets).unwrap(),
            "hero": {"gizlets": [], "next_cursor": null},
            "platform_awesome_counts": {"native": 1},
        }).to_string();
        ("application/json", owned.as_bytes())
    } else if path.starts_with("/api/v1/featured") {
        ("application/json", fixtures.featured.as_bytes())
    } else if path.starts_with("/api/v1/gizlets/github.com/gizlet/celeste-port/install") {
        owned = format!(
            r##"{{"repo":"github.com/gizlet/celeste-port","repository_id":42,"id":"dev.example.peak","name":"Snow Peak","kind":"app","category":"game","platform":"native","version":"1.4.0","tag":"v1.4.0","package":{{"file":"celeste.gzl","target":"{target}","tier":"lite","size":100000,"sha256":"0000000000000000000000000000000000000000000000000000000000000000","url":"http://127.0.0.1:{port}/download/celeste.gzl"}}}}"##
        );
        ("application/json", owned.as_bytes())
    } else if path.starts_with("/api/v1/gizlets/github.com/gizlet/celeste-port") {
        owned = format!(
            r##"{{"repo":"github.com/gizlet/celeste-port","id":"dev.example.peak","name":"Snow Peak","names":{{"zh-CN":"雪峰攀登"}},"description":"Precision pixel platformer","descriptions":{{"zh-CN":"手绘像素风精准平台跳跃"}},"kind":"app","category":"game","platform":"native","tags":["platformer","adventure"],"color":"#8a62e8","version":"1.4.0","downloads":9420,"fame":820,"awesome":true,"marks":["scanned"],"packages":[{{"file":"celeste.gzl","target":"{target}","tier":"lite","size":100000}}],"channels":{{"stable":{{"version":"1.4.0","tag":"v1.4.0"}}}}}}"##
        );
        ("application/json", owned.as_bytes())
    } else if path.starts_with("/api/v1/gizlets") {
        if path.contains("platform=naomi") || path.contains("platform=pce") {
            ("application/json", br#"{"gizlets":[],"next_cursor":null}"#)
        } else if path.contains("sort=downloads") {
            ("application/json", fixtures.gizlets_dl.as_bytes())
        } else {
            ("application/json", fixtures.gizlets.as_bytes())
        }
    } else if path.starts_with("/api/v1/runtimes") {
        ("application/json", fixtures.runtimes.as_bytes())
    } else if path.starts_with("/api/v1/updates") {
        ("application/json", fixtures.updates.as_bytes())
    } else {
        ("application/json", br#"{"ok":true}"#)
    };
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len(),
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
}

fn start_mock_store() -> (String, Arc<AtomicBool>, thread::JoinHandle<()>) {
    let target = gizlet_launcher::apps::device_target();
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock store");
    let port = listener.local_addr().unwrap().port();
    let mirror = format!("http://127.0.0.1:{port}");
    let fixtures = Arc::new(store_fixtures(&target, &mirror));
    listener.set_nonblocking(true).expect("nonblocking");
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    let fix_bg = Arc::clone(&fixtures);
    let target_bg = Arc::new(target.clone());
    let srv = thread::spawn(move || {
        while !stop_bg.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((s, _)) => {
                    let f = Arc::clone(&fix_bg);
                    let t = Arc::clone(&target_bg);
                    let st = Arc::clone(&stop_bg);
                    thread::spawn(move || handle_client(s, &f, port, &t, &st));
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });
    (mirror, stop, srv)
}

fn run_launcher(bin: &str, prefix: &Path, mirror: &str, font_dir: &str, fake_np: &str, script: &str) {
    run_launcher_window(bin, prefix, mirror, font_dir, fake_np, "640x480", script);
}

fn run_launcher_window(
    bin: &str,
    prefix: &Path,
    mirror: &str,
    font_dir: &str,
    fake_np: &str,
    window: &str,
    script: &str,
) {
    let status = Command::new(bin)
        .env("GIZLET_FRAME_LOG", prefix.join("gate-frames.csv"))
        .env("GIZLET_HIDDEN", "1")
        .env("GIZLET_CUSTOM_BATCH", "1")
        .env("GIZLET_WINDOW", window)
        .env("GIZLET_FAKE_DEVICES", "1")
        .env("GIZLET_PREFIX", prefix)
        .env("GIZLET_MIRROR", mirror)
        .env("GIZLET_FONT_DIR", font_dir)
        .env("GIZLET_FAKE_NOW_PLAYING", fake_np)
        .env("GIZLET_SCRIPT", script)
        .status()
        .expect("spawn gizlet-launcher");
    assert!(status.success(), "gizlet-launcher failed with {status} for window={window} fake_np={fake_np}");
}

#[test]
#[ignore]
fn capture_launcher_gates_g1_to_g5() {
    let bin = env!("CARGO_BIN_EXE_gizlet-launcher");
    let out_dir = PathBuf::from(
        std::env::var("LAUNCHER_GATE_PNG_DIR").unwrap_or_else(|_| "target/gate-shots".into()),
    );
    let prefix = PathBuf::from(
        std::env::var("LAUNCHER_GATE_PREFIX").unwrap_or_else(|_| "target/gate-prefix".into()),
    );
    let font_dir = std::env::var("GIZLET_FONT_DIR").unwrap_or_default();
    fs::create_dir_all(&out_dir).expect("create out dir");
    populate_prefix(&prefix);

    let (mirror, stop, srv) = start_mock_store();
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
         press l2; wait 25; shot {hl}; \
         press x; wait 25; type xj; wait 15; shot {hls}; \
         press x; wait 20; shot {hlf}; \
         press x; wait 20; press y; wait 25; type 39; wait 15; shot {hlt9}; \
         press x; wait 15; press b; wait 15; \
         press r2; press r2; wait 25; shot {ha}; \
         press r2; wait 35; shot {hp}; \
         press l2; press l2; wait 20; \
         press y; wait 25; shot {hy}; press y; wait 20; \
         press a; wait 25; shot {det}; press b; wait 20; \
         press r; press r; wait 25; shot {svc}; \
         quit",
        home = s("g1-home.png"),
        sel = s("g1-select.png"),
        fni = s("g1-fn-idle.png"),
        fnd = s("g1-fn-dark.png"),
        hf = s("g2-home-filter.png"),
        hl = s("g2-home-list.png"),
        hls = s("g2-home-list-search.png"),
        hlf = s("g2-home-list-filtered.png"),
        hlt9 = s("g2-home-list-t9.png"),
        ha = s("g2-home-all.png"),
        hp = s("g2-home-platforms.png"),
        hy = s("g2-home-y-nav.png"),
        det = s("g2-detail.png"),
        svc = s("g2-services.png"),
    );
    run_launcher(bin, &prefix, &mirror, &font_dir, "none", &g12);

    // G3: Store (zh-CN) — Featured, Downloads, Y nav, Platforms 3D picker, Store All dense list + direct search, X tags, Updates
    write_all_profile_settings(&prefix, "zh-cn", "light");
    let g3 = format!(
        "wait 25; press r; wait 50; shot {sf}; \
         press down; press right; press start; wait 15; shot {sst}; press up; wait 10; \
         press x; wait 25; shot {sx}; press b; wait 15; \
         press r2; wait 35; shot {sd}; \
         press y; wait 25; shot {sy}; press b; wait 15; \
         press r2; wait 45; shot {sp}; \
         press r2; wait 35; shot {sal}; \
         press x; wait 25; type idy/pocket-synth; wait 15; shot {sals}; \
         press x; wait 15; press b; wait 15; \
         press y; wait 15; press down; press down; press down; press down; press down; press down; press down; press a; wait 40; shot {su}; \
         quit",
        sf = s("g3-store-featured.png"),
        sst = s("g3-store-start-toast.png"),
        sd = s("g3-store-downloads.png"),
        sy = s("g3-store-y-nav.png"),
        sp = s("g3-store-platforms.png"),
        sal = s("g3-store-all-list.png"),
        sals = s("g3-store-all-search.png"),
        sx = s("g3-store-x-tags.png"),
        su = s("g3-store-updates.png"),
    );
    run_launcher(bin, &prefix, &mirror, &font_dir, "none", &g3);

    // G3-dark: Dense list + right search drawer dark theme verification
    write_all_profile_settings(&prefix, "zh-cn", "dark");
    let g3d = format!(
        "wait 25; press l2; wait 20; press x; wait 25; type gba; wait 15; shot {hld}; \
         press x; wait 15; press r; wait 40; press r2; press r2; press r2; wait 30; \
         press x; wait 25; type xj; wait 15; shot {sald}; \
         quit",
        hld = s("g2-home-list-search-dark.png"),
        sald = s("g3-store-all-search-dark.png"),
    );
    run_launcher(bin, &prefix, &mirror, &font_dir, "none", &g3d);

    // G4: Settings (zh-CN)
    write_all_profile_settings(&prefix, "zh-cn", "light");
    let g4 = format!(
        "wait 25; press l; wait 30; shot {acc}; \
         press l2; wait 20; shot {sys}; \
         press r2; wait 15; \
         press down; press down; wait 15; press a; wait 20; shot {wifi}; \
         press b; wait 10; press down; press down; press down; press down; press down; wait 15; shot {disp}; \
         press down; wait 15; shot {snd}; \
         press r2; press r2; press r2; press r2; press r2; press r2; wait 35; shot {dl}; \
         press r2; wait 50; shot {rt}; \
         press a; wait 15; press down; press down; press down; press down; press a; wait 25; shot {rtd}; \
         press b; wait 10; press b; wait 10; press l2; press l2; wait 20; \
         press home; wait 20; press down; press right; press right; press right; press a; wait 10; press b; wait 20; shot {st_dark}; \
         quit",
        acc = s("g4-set-account.png"),
        sys = s("g4-set-system.png"),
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

    // G6: Active download indicators across Store grid, top status bar, Home Shelf, and Home All Apps.
    write_all_profile_settings(&prefix, "zh-cn", "light");
    let g6 = format!(
        "wait 25; press r; wait 45; \
         press down; press right; press a; wait 30; \
         press a; wait 55; \
         press b; wait 25; shot {sdl}; \
         press l; wait 35; shot {hsdl}; \
         press r2; wait 30; shot {hadl}; press start; wait 10; shot {wait_dl}; \
         press a; wait 20; press a; wait 45; \
         quit",
        sdl = s("g6-store-downloading.png"),
        hsdl = s("g6-home-shelf-downloading.png"),
        hadl = s("g6-home-all-downloading.png"),
        wait_dl = s("g6-home-start-toast.png"),
    );
    run_launcher(bin, &prefix, &mirror, &font_dir, "none", &g6);

    // G6b: Active `.gzl` unpacking indicators on Home Shelf, Home All Apps, and top status bar.
    {
        let inbox_dir = prefix.join("device/inbox");
        let run_dir = prefix.join("device/store/inbox-run");
        let icon_dir = run_dir.join("icons");
        fs::create_dir_all(&inbox_dir).unwrap();
        fs::create_dir_all(&icon_dir).unwrap();
        let active_icon = icon_dir.join("io.gizlet.unpacking.png");
        let queued_icon = icon_dir.join("io.gizlet.unpacking2.png");
        fs::write(&active_icon, make_full_bleed_icon([22, 146, 134], [255, 224, 102])).unwrap();
        fs::write(&queued_icon, make_full_bleed_icon([98, 72, 212], [255, 168, 88])).unwrap();
        fs::write(
            inbox_dir.join("plan.json"),
            r#"{"schema":3,"id":"gate-unpack","from":"Gizlet for macOS","changes":[]}"#,
        )
        .unwrap();
        let progress = serde_json::json!({
            "plan": "gate-unpack",
            "total": 2,
            "done": 0,
            "active_id": "io.gizlet.unpacking",
            "active_kind": "App",
            "phase": "unpacking",
            "bytes_done": 640,
            "bytes_total": 1000,
            "pending": [
                {
                    "id": "io.gizlet.unpacking",
                    "kind": "App",
                    "name": "Pixel Odyssey",
                    "names": { "zh-CN": "像素奇旅" },
                    "version": "1.2.0",
                    "color": "#1fb8a6",
                    "platform": "native",
                    "category": "game",
                    "icon_path": active_icon.to_string_lossy(),
                },
                {
                    "id": "io.gizlet.unpacking2",
                    "kind": "App",
                    "name": "Star Drifter",
                    "names": { "zh-CN": "星际漂流" },
                    "version": "0.9.0",
                    "color": "#6248d4",
                    "platform": "native",
                    "category": "game",
                    "icon_path": queued_icon.to_string_lossy(),
                }
            ]
        });
        fs::write(run_dir.join("progress.json"), serde_json::to_vec(&progress).unwrap()).unwrap();
        let lock_file = fs::File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(run_dir.join("lock"))
            .unwrap();
        lock_file.lock().unwrap();

        write_all_profile_settings(&prefix, "zh-cn", "light");
        let g6u = format!(
            "wait 35; shot {hsu}; press r2; wait 30; shot {hau}; quit",
            hsu = s("g6-home-shelf-unpacking.png"),
            hau = s("g6-home-all-unpacking.png"),
        );
        run_launcher(bin, &prefix, &mirror, &font_dir, "none", &g6u);

        write_all_profile_settings(&prefix, "en", "light");
        let g6u_en = format!(
            "wait 35; shot {ehsu}; quit",
            ehsu = s("en-home-shelf-unpacking.png"),
        );
        run_launcher(bin, &prefix, &mirror, &font_dir, "none", &g6u_en);

        drop(lock_file);
        let _ = fs::remove_dir_all(&inbox_dir);
        let _ = fs::remove_dir_all(&run_dir);
    }

    // English sanity pass: verify filter drawers & 5-item Select nav never clip.
    write_all_profile_settings(&prefix, "en", "light");
    let en = format!(
        "wait 25; press y; wait 25; shot {ehy}; press b; wait 15; \
         press x; wait 25; shot {ehf}; press b; wait 15; \
         press select; wait 25; shot {esel}; press b; wait 15; \
         press r; press r; wait 35; press x; wait 25; shot {esf}; \
         quit",
        ehy = s("en-home-y-nav.png"),
        ehf = s("en-home-filter.png"),
        esel = s("en-select-5.png"),
        esf = s("en-store-x-tags.png"),
    );
    run_launcher(bin, &prefix, &mirror, &font_dir, "single_track", &en);

    stop.store(true, Ordering::Relaxed);
    let _ = srv.join();

    for expected in [
        "g1-home.png", "g1-select.png", "g1-fn-idle.png", "g1-fn-dark.png",
        "g2-home-filter.png", "g2-home-list.png", "g2-home-list-search.png", "g2-home-list-filtered.png", "g2-home-list-t9.png", "g2-home-list-search-dark.png", "g2-home-all.png", "g2-home-platforms.png", "g2-home-y-nav.png", "g2-services.png", "g2-detail.png",
        "g3-store-featured.png", "g3-store-start-toast.png", "g3-store-downloads.png", "g3-store-y-nav.png", "g3-store-platforms.png", "g3-store-all-list.png", "g3-store-all-search.png", "g3-store-all-search-dark.png", "g3-store-x-tags.png", "g3-store-updates.png",
        "g4-set-account.png", "g4-set-system.png", "g4-set-wifi-right.png", "g4-set-display.png", "g4-set-sound.png", "g4-set-downloads.png", "g4-set-runtimes.png", "g4-set-runtime-detail.png", "g4-set-storage-dark.png",
        "g5-select-6.png", "g5-fn-music.png", "g5-np-track.png", "g5-np-live.png", "g5-np-select.png", "g5-np-dark.png",
        "g6-home-start-toast.png", "g6-store-downloading.png", "g6-home-shelf-downloading.png", "g6-home-all-downloading.png",
        "g6-home-shelf-unpacking.png", "g6-home-all-unpacking.png", "en-home-shelf-unpacking.png",
        "en-home-y-nav.png", "en-home-filter.png", "en-select-5.png", "en-store-x-tags.png",
    ] {
        let p = out_dir.join(expected);
        let meta = fs::metadata(&p).unwrap_or_else(|e| panic!("missing {expected}: {e}"));
        assert!(meta.len() > 1000, "{expected} unexpectedly tiny ({} bytes)", meta.len());
    }
}

#[test]
#[ignore]
fn capture_launcher_multiscreen_gates() {
    let bin = env!("CARGO_BIN_EXE_gizlet-launcher");
    let out_dir = PathBuf::from(
        std::env::var("LAUNCHER_GATE_PNG_DIR").unwrap_or_else(|_| "target/gate-shots-multi".into()),
    );
    // Use an isolated fixture when both ignored tests run in parallel.
    let prefix = PathBuf::from(
        std::env::var("LAUNCHER_GATE_PREFIX").unwrap_or_else(|_| "target/gate-prefix".into()),
    ).with_extension("multiscreen");
    let font_dir = std::env::var("GIZLET_FONT_DIR").unwrap_or_default();
    fs::create_dir_all(&out_dir).expect("create out dir");
    populate_prefix(&prefix);
    let (mirror, stop, srv) = start_mock_store();
    run_launcher(bin, &prefix, &mirror, &font_dir, "none", "wait 2; quit");

    // A playing track adds Now Playing between Home and Store. Check the actual
    // page at each shot using the frame log, so routing changes cannot silently
    // replace a Store screenshot with a different page.
    let cases = [
        ("home", "Home", "wait 35"),
        ("fn-quick", "Home", "press home; wait 20"),
        ("home-filter", "Home", "press b; wait 15; press x; wait 20"),
        ("now-playing", "NowPlaying", "press b; wait 15; press r; wait 22"),
        ("store-featured", "Store", "press r; wait 45"),
        ("store-filter", "Store", "press x; wait 20"),
        ("store-detail", "StoreDetail", "press b; wait 15; press down; press right; press a; wait 30"),
        ("direct-lookup", "Store", "press b; wait 20; press y; wait 15; press down; press down; press down; press down; press down; press down; press down; press a; wait 20"),
        ("github", "Store", "type gizlet/star-drift; wait 15"),
        ("short-id", "Store", "press l; wait 10"),
        ("t9", "Store", "press r2; wait 15"),
        ("settings", "Settings", "press x; wait 15; press r; press r; wait 25"),
        ("sound", "Settings", "press r2; press r2; press r2; press r2; press r2; press r2; press r2; press r2; wait 28"),
        ("battery", "Settings", "press r2; wait 24"),
    ];
    for (window, lang, theme) in [
        ("640x480", "en", "light"),
        ("720x608", "en", "dark"),
        ("720x720", "zh-cn", "light"),
        ("1024x600", "en", "light"),
        ("1024x768", "zh-cn", "dark"),
    ] {
        write_all_profile_settings(&prefix, lang, theme);
        let mut frame = 0usize;
        let mut script = String::new();
        let mut shots = Vec::new();
        for (name, page, commands) in cases {
            let file = out_dir.join(format!("{window}-{name}.png"));
            for cmd in commands.split("; ") {
                // Each scripted command consumes a frame, plus N idle frames for wait N.
                frame += 1 + cmd.strip_prefix("wait ").map_or(0, |n| n.parse::<usize>().unwrap());
            }
            script.push_str(&format!("{commands}; shot {}; ", file.display()));
            shots.push((file, page, frame));
            frame += 1;
        }
        script.push_str("quit");
        run_launcher_window(bin, &prefix, &mirror, &font_dir, "single_track", window, &script);
        let log = fs::read_to_string(prefix.join("gate-frames.csv")).unwrap();
        fs::write(out_dir.join(format!("{window}-frames.csv")), &log).unwrap();
        let (w, h) = window.split_once('x').unwrap();
        for (file, page, frame) in shots {
            let png = fs::read(&file).unwrap_or_else(|e| panic!("missing {}: {e}", file.display()));
            assert!(png.len() > 1000 && png.starts_with(b"\x89PNG"), "bad capture {file:?}");
            // Retina captures use physical pixels.
            let width = u32::from_be_bytes(png[16..20].try_into().unwrap());
            let height = u32::from_be_bytes(png[20..24].try_into().unwrap());
            assert_eq!(width * h.parse::<u32>().unwrap(), height * w.parse::<u32>().unwrap(), "{file:?}");
            let row = log.lines().find(|r| r.starts_with(&format!("{frame},"))).expect("missing frame");
            assert_eq!(row.split(',').nth(1), Some(page), "incorrect page in {file:?}");
        }
    }
    stop.store(true, Ordering::Relaxed);
    let _ = srv.join();
}
