//! Store catalog queries (`Store::list_catalog`) against a local stand-in for gizlet.io:
//! category + optional runtime platform filtering, multi-target merge ordered by cumulative
//! Fame, case-insensitive repo deduplication, per-target cursor pagination, and cursor
//! preservation when one target fails transiently during pagination.
#![cfg(all(unix, not(feature = "gizlet-os")))]

use gizlet_launcher::apps::Library;
use gizlet_launcher::store::Store;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

struct TestDir(PathBuf);

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn handle(mut stream: TcpStream, seen: &Mutex<Vec<String>>) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let path = line.split_whitespace().nth(1).unwrap_or("").to_string();
    loop {
        let mut header = String::new();
        reader.read_line(&mut header)?;
        if header.trim().is_empty() {
            break;
        }
    }
    if path == "/__stop" {
        stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")?;
        return Ok(());
    }
    seen.lock().unwrap().push(path.clone());

    let (status, body) = if !path.contains("kind=") {
        if path.contains("target=aarch64-unknown-linux-musl") {
            (
                200,
                serde_json::json!({
                    "gizlets": [
                        { "repo": "github.com/gizlet/overeaten", "id": "io.gizlet.overeaten", "name": "Overeaten", "kind": "app", "category": "game", "fame": 223, "created_at": "2026-10-01T00:00:00.000Z", "updated_at": "2026-10-01T00:00:00.000Z" },
                        { "repo": "github.com/gizlet/musl-featured", "id": "io.gizlet.musl", "name": "Musl Featured", "kind": "app", "category": "game", "fame": 600, "created_at": "2026-10-01T00:00:00.000Z", "updated_at": "2026-10-01T00:00:00.000Z" }
                    ],
                    "next_cursor": null
                })
                .to_string(),
            )
        } else {
            (
                200,
                serde_json::json!({
                    "gizlets": [
                        { "repo": "GITHUB.COM/GIZLET/OVEREATEN", "id": "io.gizlet.overeaten", "name": "Overeaten", "kind": "app", "category": "game", "fame": 223, "created_at": "2026-10-01T00:00:00.000Z", "updated_at": "2026-10-01T00:00:00.000Z" },
                        { "repo": "github.com/gizlet/rt", "id": "io.gizlet.rt", "name": "RT", "kind": "runtime", "fame": 9999 }
                    ],
                    "next_cursor": null
                })
                .to_string(),
            )
        }
    } else if path.contains("platform=snes") && path.contains("cursor=page2") {
        if path.contains("target=aarch64-unknown-linux-musl") {
            // Transient server error on secondary target during pagination: its cursor must stay intact.
            (500, serde_json::json!({ "error": { "code": "internal", "message": "boom" } }).to_string())
        } else {
            (
                200,
                serde_json::json!({
                    "gizlets": [
                        { "repo": "gizlet.io/snes/earthbound", "id": "io.gizlet.snes.eb", "name": "EarthBound", "kind": "app", "category": "game", "platform": "snes", "fame": 800 }
                    ],
                    "next_cursor": null
                })
                .to_string(),
            )
        }
    } else if path.contains("platform=snes") {
        (
            200,
            serde_json::json!({
                "gizlets": [
                    { "repo": "gizlet.io/snes/chrono", "id": "io.gizlet.snes.chrono", "name": "Chrono", "kind": "app", "category": "game", "platform": "snes", "fame": 1500 }
                ],
                "next_cursor": "page2"
            })
            .to_string(),
        )
    } else if path.contains("platform=nes") && path.contains("cursor=48") {
        (
            200,
            serde_json::json!({
                "gizlets": [
                    { "repo": "gizlet.io/nes/from-below", "id": "io.gizlet.nes.fb", "name": "From Below", "kind": "app", "category": "game", "platform": "nes", "fame": 400 },
                    { "repo": "GIZLET.IO/NES/FROM-BELOW", "id": "io.gizlet.nes.fb", "name": "From Below", "kind": "app", "category": "game", "platform": "nes", "fame": 400 }
                ],
                "next_cursor": null
            })
            .to_string(),
        )
    } else if path.contains("platform=nes") {
        if path.contains("target=aarch64-unknown-linux-musl") {
            (
                200,
                serde_json::json!({
                    "gizlets": [
                        { "repo": "gizlet.io/nes/mages", "id": "io.gizlet.nes.mages", "name": "Micro Mages", "kind": "app", "category": "game", "platform": "nes", "fame": 2500 },
                        { "repo": "gizlet.io/nes/musl-only", "id": "io.gizlet.nes.musl", "name": "Musl NES", "kind": "app", "category": "game", "platform": "nes", "fame": 1200 }
                    ],
                    "next_cursor": null
                })
                .to_string(),
            )
        } else {
            (
                200,
                serde_json::json!({
                    "gizlets": [
                        { "repo": "gizlet.io/nes/blade", "id": "io.gizlet.nes.blade", "name": "Blade", "kind": "app", "category": "game", "platform": "nes", "fame": 900 },
                        { "repo": "GIZLET.IO/NES/MAGES", "id": "io.gizlet.nes.mages", "name": "Micro Mages", "kind": "app", "category": "game", "platform": "nes", "fame": 2500 }
                    ],
                    "next_cursor": "48"
                })
                .to_string(),
            )
        }
    } else {
        (
            200,
            serde_json::json!({
                "gizlets": [
                    { "repo": "github.com/gizlet/browser", "id": "io.gizlet.browser", "name": "Browser", "kind": "app", "category": "app", "platform": "native", "fame": 3100 }
                ],
                "next_cursor": null
            })
            .to_string(),
        )
    };

    write!(
        stream,
        "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(body.as_bytes())
}

#[test]
fn list_catalog_filters_merges_paginates_and_preserves_failed_target_cursors() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let origin = format!("http://127.0.0.1:{}", addr.port());
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen_srv = Arc::clone(&seen);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let _ = handle(stream, &seen_srv);
        }
    });

    let dir = TestDir(std::env::temp_dir().join(format!("gizlet-store-catalog-{}", std::process::id())));
    let _ = fs::remove_dir_all(&dir.0);
    fs::create_dir_all(&dir.0).unwrap();

    // Exercise handheld dual-target union (gnu + musl) in this isolated test binary.
    std::env::set_var("GIZLET_MIRROR", &origin);
    std::env::set_var("GIZLET_TARGET", "aarch64-unknown-linux-gnu");
    let library = Library::new(dir.0.clone());
    let store = Store::new(&library);

    // 1. Page 1 of Games + NES merges both targets, deduplicates case-insensitively,
    //    and sorts by cumulative Fame descending.
    let p1 = store.list_catalog("game", Some("nes"), None).unwrap();
    let repos: Vec<String> = p1.gizlets.iter().map(|g| g.repo.to_ascii_lowercase()).collect();
    assert_eq!(repos, ["gizlet.io/nes/mages", "gizlet.io/nes/musl-only", "gizlet.io/nes/blade"]);
    assert!(p1.has_more());
    assert_eq!(p1.next_cursors, vec![Some("48".into()), None]);

    // 2. Page 2 requests only the target that still has a cursor, deduplicates within the page,
    //    and clears next_cursors once exhausted.
    let before_p2 = seen.lock().unwrap().len();
    let p2 = store.list_catalog("game", Some("nes"), Some(&p1.next_cursors)).unwrap();
    assert_eq!(p2.gizlets.len(), 1);
    assert_eq!(p2.gizlets[0].repo, "gizlet.io/nes/from-below");
    assert!(!p2.has_more());
    let p2_reqs = seen.lock().unwrap()[before_p2..].to_vec();
    assert_eq!(p2_reqs.len(), 1, "finished musl target should not be re-queried: {p2_reqs:?}");
    assert!(p2_reqs[0].contains("kind=app&category=game&platform=nes&limit=48&cursor=48"), "{p2_reqs:?}");

    // 3. Apps + All omits `platform=`.
    let before_apps = seen.lock().unwrap().len();
    let apps_all = store.list_catalog("app", None, None).unwrap();
    assert_eq!(apps_all.gizlets.len(), 1);
    assert_eq!(apps_all.gizlets[0].repo, "github.com/gizlet/browser");
    let app_reqs = seen.lock().unwrap()[before_apps..].to_vec();
    assert_eq!(app_reqs.len(), 2, "queries both gnu and musl targets: {app_reqs:?}");
    assert!(app_reqs.iter().all(|p| p.contains("kind=app&category=app&limit=48") && !p.contains("platform=")), "{app_reqs:?}");

    // 4. Partial failure on pagination preserves the failing target's cursor while advancing the succeeding one.
    let snes1 = store.list_catalog("game", Some("snes"), None).unwrap();
    assert_eq!(snes1.next_cursors, vec![Some("page2".into()), Some("page2".into())]);
    let snes2 = store.list_catalog("game", Some("snes"), Some(&snes1.next_cursors)).unwrap();
    assert_eq!(snes2.gizlets.len(), 1);
    assert_eq!(snes2.gizlets[0].repo, "gizlet.io/snes/earthbound");
    assert_eq!(snes2.next_cursors, vec![None, Some("page2".into())], "failed musl cursor must be preserved");

    // 5. Store::featured() queries listed gizlets across targets without any mark/sort filter,
    //    strips runtimes, deduplicates, ranks by default score, and persists featured-list.json.
    let before_featured = seen.lock().unwrap().len();
    let featured = store.featured().unwrap();
    let featured_repos: Vec<String> = featured.iter().map(|g| g.repo.to_ascii_lowercase()).collect();
    assert_eq!(featured_repos, ["github.com/gizlet/musl-featured", "github.com/gizlet/overeaten"]);
    let featured_reqs = seen.lock().unwrap()[before_featured..].to_vec();
    assert_eq!(featured_reqs.len(), 2, "featured queries both gnu and musl targets: {featured_reqs:?}");
    assert!(
        featured_reqs.iter().all(|p| p.contains("hosted=1&split=1&limit=48") && !p.contains("mark=") && !p.contains("sort=") && !p.contains("kind=")),
        "{featured_reqs:?}"
    );
    assert_eq!(
        store.featured_saved().unwrap().iter().map(|g| g.repo.to_ascii_lowercase()).collect::<Vec<_>>(),
        featured_repos
    );
    assert!(dir.0.join("device/store/featured-list.json").is_file());

    std::env::remove_var("GIZLET_MIRROR");
    std::env::remove_var("GIZLET_TARGET");
}
