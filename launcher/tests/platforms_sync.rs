//! Integration test for `Store::sync_platforms` (`GET /api/v1/platforms` + ETag/304 + disk cache).
#![cfg(unix)]

use gizlet_launcher::apps::Library;
use gizlet_launcher::platforms;
use gizlet_launcher::store::Store;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

#[test]
fn sync_platforms_fetches_caches_honors_304_and_tolerates_404() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let origin = format!("http://{addr}");
    // Isolated integration test process: safe to point GIZLET_MIRROR at our loopback server.
    std::env::set_var("GIZLET_MIRROR", &origin);

    let hits = Arc::new(AtomicUsize::new(0));
    let hits_bg = Arc::clone(&hits);
    let body = serde_json::json!({
        "platforms": [{
            "id": "coleco",
            "name": "ColecoVision",
            "names": { "zh-CN": "科莱科" },
            "aliases": ["colecovision"],
            "folder_hints": ["coleco"],
            "color": "#336699",
            "sort_order": 410,
            "enabled": true
        }]
    })
    .to_string();

    let server = std::thread::spawn(move || {
        for _ in 0..3 {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase();
            let count = hits_bg.fetch_add(1, Ordering::SeqCst);
            assert!(
                req.starts_with("get /api/v1/platforms "),
                "unexpected request #{count}: {req}"
            );
            let resp = match count {
                0 => format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nETag: W/\"plat-v1\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                ),
                1 => {
                    assert!(
                        req.contains("if-none-match: w/\"plat-v1\""),
                        "expected If-None-Match header on second request, got: {req}"
                    );
                    "HTTP/1.1 304 Not Modified\r\nETag: W/\"plat-v1\"\r\nConnection: close\r\n\r\n"
                        .to_string()
                }
                _ => "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    .to_string(),
            };
            stream.write_all(resp.as_bytes()).unwrap();
        }
    });

    let dir = std::env::temp_dir().join(format!("gizlet-sync-platforms-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let lib = Library::new(dir.clone());
    let store = Store::with_api(&lib, &format!("{origin}/api"));

    let first = store.sync_platforms().expect("first sync 200");
    assert_eq!(first.etag(), Some("W/\"plat-v1\""));
    assert_eq!(first.display_name("colecovision", "zh-CN"), Some("科莱科"));
    assert_eq!(first.color_hex("coleco"), Some(0x336699));
    assert!(platforms::cache_path(&dir).is_file());
    assert_eq!(platforms::current().canonical_id("colecovision"), Some("coleco"));

    let second = store.sync_platforms().expect("second sync 304");
    assert_eq!(second.etag(), Some("W/\"plat-v1\""));
    assert_eq!(second.display_name("coleco", "en"), Some("ColecoVision"));

    // Simulate cold startup reload from disk cache.
    platforms::update_current(platforms::PlatformRegistry::default_builtin());
    assert_eq!(platforms::current().canonical_id("coleco"), None);
    platforms::load_into_current(&dir);
    assert_eq!(platforms::current().canonical_id("coleco"), Some("coleco"));

    // 404 from older server keeps existing cached registry intact.
    let third = store.sync_platforms().expect("third sync 404 fallback");
    assert_eq!(third.canonical_id("coleco"), Some("coleco"));
    assert_eq!(hits.load(Ordering::SeqCst), 3);

    server.join().unwrap();
    let _ = fs::remove_dir_all(&dir);
}
