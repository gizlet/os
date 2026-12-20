//! Store catalog queries (`Store::list_catalog`) against a local stand-in for gizlet.io:
//! category + optional runtime platform filtering, multi-target merge ordered by cumulative
//! Fame, case-insensitive repo deduplication, per-target cursor pagination, and cursor
//! preservation when one target fails transiently during pagination.
#![cfg(all(unix, not(feature = "gizlet-os")))]

use gizlet_launcher::apps::Library;
use gizlet_launcher::store::{CatalogQuery, CatalogSort, Store};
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
    let mut conditional = false;
    loop {
        let mut header = String::new();
        reader.read_line(&mut header)?;
        if header.trim().is_empty() {
            break;
        }
        conditional |= header.trim().eq_ignore_ascii_case("if-none-match: W/\"home\"");
    }
    if path == "/__stop" {
        stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")?;
        return Ok(());
    }
    seen.lock().unwrap().push(path.clone());

    if path.starts_with("/legacy/v1/store/home?") {
        return stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    }
    if path.starts_with("/api/v1/store/home?") && conditional {
        return stream.write_all(b"HTTP/1.1 304 Not Modified\r\nETag: W/\"home\"\r\nConnection: close\r\n\r\n");
    }
    let compat = "aarch64-unknown-linux-musl";
    let ranked = serde_json::json!([
        { "repo":"github.com/o/recent", "id":"dev.recent", "name":"Recent", "fame":1 },
        { "repo":"github.com/o/older", "id":"dev.older", "name":"Older", "fame":300 }
    ]);
    let (status, body) = if path.starts_with("/api/v1/store/home?") {
        (200, serde_json::json!({
            "compat": compat,
            "featured": {"gizlets": ranked, "next_cursor": "merged/value+"},
            "hero": {"gizlets": [{"repo":"github.com/o/slide", "id":"dev.slide", "name":"Slide", "hero":true}]},
            "platform_awesome_counts": {"native": 3}
        }).to_string())
    } else if path.starts_with("/api/v1/featured?") {
        (200, serde_json::json!({"compat":compat, "platform_awesome_counts":{"native":3}}).to_string())
    } else if path.contains("awesome=1") {
        (200, serde_json::json!({"compat":compat, "gizlets":ranked, "next_cursor":null}).to_string())
    } else if !path.contains("kind=") {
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
        "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nETag: W/\"home\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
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

    // New API: one request for the initial screen, one per page, no client rank calculation.
    let home = store.store_home().unwrap().unwrap();
    assert_eq!(home.featured.next_cursors, vec![Some("merged/value+".into())]);
    assert_eq!(home.featured.gizlets[0].name, "Recent");
    assert_eq!(home.hero.gizlets[0].name, "Slide");
    assert_eq!(home.counts["native"], 3);
    let query = CatalogQuery { awesome: Some(true), sort: CatalogSort::Default, ..CatalogQuery::default() };
    let next = store.list_gizlets(&query, Some(&home.featured.next_cursors)).unwrap();
    assert_eq!(next.next_cursors, vec![None]);
    assert_eq!(next.gizlets[0].name, "Recent", "higher Fame must not override server order");
    assert!(!store.list_gizlets(&query, Some(&next.next_cursors)).unwrap().has_more());
    assert_eq!(store.list_gizlets(&query, None).unwrap().gizlets[0].name, "Recent");
    assert_eq!(store.platform_counts().unwrap()["native"], 3);
    let requests = std::mem::take(&mut *seen.lock().unwrap());
    assert_eq!(requests.len(), 4, "{requests:?}");
    assert!(requests[0].starts_with("/api/v1/store/home?"));
    assert!(requests[1].contains("cursor=merged%2Fvalue%2B"), "{requests:?}");
    assert!(requests[2].contains("view=launcher"));
    assert!(requests[3].contains("view=counts"));
    for path in &requests {
        for param in ["target=aarch64-unknown-linux-gnu", "compat=aarch64-unknown-linux-musl", "hosted=1", "split=2", "channel=dev"] {
            assert!(path.contains(param), "{path}");
        }
    }

    assert!(!home.revalidated);
    store.save_home(&home);
    let again = store.store_home().unwrap().unwrap();
    assert!(again.revalidated, "a 304 must reuse the matching on-disk home");
    assert_eq!(again.featured.next_cursors, home.featured.next_cursors);
    let legacy = Store::with_api(&library, &format!("{origin}/legacy"));
    assert!(legacy.cached_home().is_none());
    assert!(legacy.store_home().unwrap().is_none(), "unsupported endpoint selects legacy discovery");
    assert_eq!(std::mem::take(&mut *seen.lock().unwrap()).len(), 2);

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
        featured_reqs.iter().all(|p| p.contains("hosted=1&split=2&limit=48") && !p.contains("mark=") && !p.contains("sort=") && !p.contains("kind=")),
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
