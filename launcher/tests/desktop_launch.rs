#![cfg(all(unix, not(feature = "gizlet-os")))]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;

struct TestDir(PathBuf);

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Places a package as `gizlet install` leaves it: a manifest with `extra`
/// fields and an entry that prints the app's ID and save folder.
fn place(root: &std::path::Path, id: &str, extra: serde_json::Value) {
    let app = root.join("device/packages/apps").join(id);
    fs::create_dir_all(&app).unwrap();
    let mut manifest = serde_json::json!({
        "id": id,
        "name": "Desktop Test",
        "version": "1.0.0",
        "tier": "lite",
        "target": gizlet_packages::apps::device_target(),
        "entry": "hello",
    });
    manifest.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    fs::write(app.join(gizlet_packages::apps::MANIFEST), manifest.to_string()).unwrap();
    let entry = app.join("hello");
    fs::write(&entry, "#!/bin/sh\ntest -d \"$GIZLET_SHARED_DIR\" && test \"$GIZLET_SHARED_DIR\" = \"$GIZLET_PREFIX/device/shared/$GIZLET_APP_ID\" || exit 1\nprintf '%s\\n' \"$GIZLET_APP_ID\" \"$GIZLET_SAVE_DIR\"\n").unwrap();
    fs::set_permissions(&entry, fs::Permissions::from_mode(0o755)).unwrap();
}

/// What the desktop shelf runs: gizlet-launcher re-execs itself with these arguments.
fn run(root: &std::path::Path, id: &str) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_gizlet-launcher"))
        .args(["run", id])
        .env("GIZLET_PREFIX", root)
        .output()
        .unwrap()
}

fn cli(root: &std::path::Path, args: &[&str]) -> String {
    let child = Command::new(env!("CARGO_BIN_EXE_gizlet-cli")).args(args).env("GIZLET_PREFIX", root).output().unwrap();
    assert!(child.status.success(), "{args:?}: {child:?}");
    String::from_utf8(child.stdout).unwrap()
}

#[test]
fn first_party_clients_follow_the_device_site() {
    use gizlet_base::{sites, stun};
    use gizlet_packages::{apps, ota, store::Store};
    use std::io::{BufRead, BufReader, Write};
    use std::net::{SocketAddr, TcpListener, UdpSocket};
    use std::sync::{atomic::{AtomicUsize, Ordering}, Arc, Mutex};

    if let Ok(mode) = std::env::var("GIZLET_TEST_SITE_CLIENT") {
        // Redirect-contract cases exercise the mock curl path on https://gizlet.cc
        // without resolving live DNS or hitting direct mirror IPv4 HTTPS.
        if std::env::var_os("GIZLET_TEST_DISABLE_MIRROR_IP").is_some() {
            gizlet_base::mirror_ip::record_fallback("gizlet.cc");
        }
        let current = ota::installed();
        assert!(matches!(ota::check(&current).unwrap(), ota::CheckOutcome::Current));
        let library = apps::Library::open();
        let store = Store::new(&library);
        if let Ok(expected) = std::env::var("GIZLET_TEST_EXPECTED_ORIGIN") {
            assert_eq!(store.api_url(), format!("{expected}/api"));
            assert_eq!(
                store.resolved_asset_url("https://gizlet.io/assets/fixture.png"),
                format!("{expected}/assets/fixture.png")
            );
        }
        if mode == "http" {
            assert!(store.image("https://gizlet.io/assets/fixture.png").unwrap().exists());
            let error = store.install(&library, "github.com/fixture/test", None, &mut |_| {}).err().unwrap();
            assert!(error.to_string().contains("no zip directory"), "{error}");
        }
        return;
    }
    let root = TestDir(std::env::temp_dir().join(format!("gizlet-site-cli-{}", std::process::id())));
    let bin = root.0.join("bin");
    let settings = root.0.join("device/settings");
    let requests = root.0.join("requests");
    fs::create_dir_all(&bin).unwrap();
    fs::create_dir_all(&settings).unwrap();
    let stun_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    let stun_addr = stun_sock.local_addr().unwrap();
    let stun_hits = Arc::new(AtomicUsize::new(0));
    let stun_hits_srv = Arc::clone(&stun_hits);
    let jp_endpoint: SocketAddr = "202.12.27.33:54321".parse().unwrap();
    std::thread::spawn(move || {
        let mut buf = [0u8; 256];
        while let Ok((n, from)) = stun_sock.recv_from(&mut buf) {
            if n >= 20 {
                stun_hits_srv.fetch_add(1, Ordering::SeqCst);
                let mut txid = [0u8; 12];
                txid.copy_from_slice(&buf[8..20]);
                let resp = stun::build_binding_response(txid, jp_endpoint);
                let _ = stun_sock.send_to(&resp, from);
            }
        }
    });
    let stun_env = stun_addr.to_string();

    let curl = bin.join("curl");
    fs::write(&curl, r#"#!/bin/sh
output=
opt_in=
for argument do
    if [ "${save_next:-}" = yes ]; then output=$argument; save_next=no; continue; fi
    case "$argument" in
        'X-Gizlet-Download-Redirect: 1') opt_in=1 ;;
        -o|--output) save_next=yes ;;
        http://*|https://*) url=$argument ;;
    esac
done
printf '%s\n' "$url" >> "$GIZLET_TEST_SITE_REQUESTS"
case "$url" in
    https://gizlet.cc/assets/releases/v1.2.3/manifest.json)
        test "$opt_in" = 1 || exit 22
        if [ -z "$GIZLET_TEST_REDIRECT" ]; then
            printf '%s\n' '{"tag":"v1.2.3","schema_version":1}' > "$output"
            printf '200\n'
        elif [ -n "$GIZLET_TEST_REDIRECT_SECOND" ] && [ -f "$GIZLET_TEST_SITE_REQUESTS.resign" ]; then
            printf '307\n%s' "$GIZLET_TEST_REDIRECT_SECOND"
        else
            printf '307\n%s' "$GIZLET_TEST_REDIRECT"
        fi
        exit 0 ;;
    *) test -z "$opt_in" || exit 22 ;;
esac
case "$url" in
    https://dl.gizway.com/assets/releases/v1.2.3/manifest.json|https://dl.gizway.com/assets/releases/v1.2.3/manifest.json\?*)
        if [ "$GIZLET_TEST_CDN_STATUS" = "403-then-200" ]; then
            if [ ! -f "$GIZLET_TEST_SITE_REQUESTS.resign" ]; then
                : > "$GIZLET_TEST_SITE_REQUESTS.resign"
                printf '403\n'
                printf 'curl: (22) HTTP 403 for %s\n' "$url" >&2
                exit 22
            fi
            printf '%s\n' '{"tag":"v1.2.3","schema_version":1}' > "$output"
            printf '200\n'
        elif [ "$GIZLET_TEST_CDN_STATUS" = "403" ]; then
            printf '403\n'
            printf 'curl: (22) HTTP 403 for %s\n' "$url" >&2
            exit 22
        else
            printf '%s\n' '{"tag":"v1.2.3","schema_version":1}' > "$output"
            printf '%s\n' "${GIZLET_TEST_CDN_STATUS:-200}"
        fi ;;
    https://223.5.5.5/resolve*|https://1.1.1.1/dns-query*) printf '%s\n' '{"Status":0,"Answer":[{"name":"sites.gizlet.io.","type":16,"data":"cn: mirror.test,jp: tokyo.test"}]}' ;;
    */api/v1/os/releases/latest) printf '%s\n' '{"tag":"v1.2.3","manifest_url":"https://gizlet.io/assets/releases/v1.2.3/manifest.json"}' > "$output" ;;
    */assets/releases/v1.2.3/manifest.json) printf '%s\n' '{"tag":"v1.2.3","schema_version":1}' > "$output" ;;
    */assets/fixture.gzl) printf 'fixture package bytes' > "$output" ;;
    *) exit 22 ;;
esac
"#).unwrap();
    fs::set_permissions(&curl, fs::Permissions::from_mode(0o755)).unwrap();
    let env = |command: &mut Command| {
        command.env("GIZLET_PREFIX", &root.0)
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .env("GIZLET_TEST_SITE_REQUESTS", &requests)
            .env("GIZLET_STUN_SERVERS", &stun_env)
            .env_remove("GIZLET_MIRROR")
            .env_remove("GIZLET_TEST_DISABLE_MIRROR_IP");
    };
    let cli = |args: &[&str]| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_gizlet-cli"));
        env(child.args(args));
        let output = child.output().unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let links = gizlet_base::network::links();
    let auto_host = if links.is_empty() {
        "gizlet.io"
    } else {
        "tokyo.test"
    };
    assert_eq!(cli(&["network", "site"]), format!("https://{auto_host}\n"));
    if !links.is_empty() {
        let cached = sites::cached_on(&root.0, gizlet_base::network::key(&links)).unwrap();
        assert_eq!(cached.time_zone(), Some("Asia/Tokyo"));
        assert_eq!(cached.endpoint, Some(jp_endpoint));
        assert_eq!(cli(&["network", "endpoint"]), format!("{jp_endpoint}\n"));
    }
    fs::write(settings.join("mirrors.txt"), "cn: mirror.test,jp: tokyo.test").unwrap();
    let preferences = sites::Preferences { region: Some("cn".into()), ..sites::Preferences::default() };
    preferences.save(&root.0).unwrap();
    assert_eq!(cli(&["network", "site"]), "https://mirror.test\n");
    let mut child = Command::new(std::env::current_exe().unwrap());
    env(child.args(["--exact", "first_party_clients_follow_the_device_site"])
        .env("GIZLET_TEST_SITE_CLIENT", "resolve")
        .env("GIZLET_TEST_EXPECTED_ORIGIN", "https://mirror.test"));
    let output = child.output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let seen = fs::read_to_string(&requests).unwrap();
    assert!(!seen.contains("https://ip.guide/"), "{seen}");
    for path in ["/api/v1/os/releases/latest", "/assets/releases/v1.2.3/manifest.json"] {
        assert!(seen.lines().any(|url| url.starts_with(&format!("https://mirror.test{path}"))), "{seen}");
    }

    // HTTPS override resolves all first-party URLs to the override origin without DNS/STUN lookups.
    fs::write(&requests, "").unwrap();
    let hits_before_override = stun_hits.load(Ordering::SeqCst);
    let mut site_cmd = Command::new(env!("CARGO_BIN_EXE_gizlet-cli"));
    env(site_cmd.args(["network", "site"]));
    let site_out = site_cmd.env("GIZLET_MIRROR", "https://override.test/").output().unwrap();
    assert!(site_out.status.success(), "{site_out:?}");
    assert_eq!(String::from_utf8(site_out.stdout).unwrap(), "https://override.test\n");
    let mut client_cmd = Command::new(std::env::current_exe().unwrap());
    env(client_cmd.args(["--exact", "first_party_clients_follow_the_device_site"])
        .env("GIZLET_TEST_SITE_CLIENT", "resolve")
        .env("GIZLET_TEST_EXPECTED_ORIGIN", "https://override.test"));
    let client_out = client_cmd.env("GIZLET_MIRROR", "https://override.test/").output().unwrap();
    assert!(client_out.status.success(), "{client_out:?}");
    let seen = fs::read_to_string(&requests).unwrap();
    assert!(!seen.contains("223.5.5.5") && !seen.contains("1.1.1.1") && !seen.contains("doh.pub") && !seen.contains("myip"), "{seen}");
    assert_eq!(stun_hits.load(Ordering::SeqCst), hits_before_override, "GIZLET_MIRROR must skip STUN");
    for path in ["/api/v1/os/releases/latest", "/assets/releases/v1.2.3/manifest.json"] {
        assert!(seen.lines().any(|url| url.starts_with(&format!("https://override.test{path}"))), "{seen}");
    }

    // The API and the CDN must not receive the opt-in header. A redirect can
    // only replace the original hostname once, keeping the release path intact
    // while allowing optional signed CDN query parameters.
    let redirected = |target: &str, status: &str, second: &str| {
        fs::write(&requests, "").unwrap();
        let _ = fs::remove_file(format!("{}.resign", requests.display()));
        let mut command = Command::new(std::env::current_exe().unwrap());
        env(command.args(["--exact", "first_party_clients_follow_the_device_site"]));
        let output = command.env("GIZLET_MIRROR", "https://gizlet.cc").env("GIZLET_TEST_SITE_CLIENT", "resolve")
            .env("GIZLET_TEST_DISABLE_MIRROR_IP", "1")
            .env("GIZLET_TEST_REDIRECT", target).env("GIZLET_TEST_CDN_STATUS", status)
            .env("GIZLET_TEST_REDIRECT_SECOND", second).output().unwrap();
        (output.status.success(), fs::read_to_string(&requests).unwrap(), String::from_utf8_lossy(&output.stderr).into_owned())
    };
    let cdn = "https://dl.gizway.com/assets/releases/v1.2.3/manifest.json";
    let signed_cdn = format!("{cdn}?token=1797242700-rand-0-0123456789abcdef");
    let fresh_cdn = format!("{cdn}?t=1797243300&sign=fresh_token");
    let (direct, log, _) = redirected("", "200", "");
    assert!(direct && log.lines().count() == 2, "{log}");
    let (ok, log, _) = redirected(cdn, "200", "");
    assert!(ok, "{log}");
    assert_eq!(log.lines().collect::<Vec<_>>(), [
        "https://gizlet.cc/api/v1/os/releases/latest", "https://gizlet.cc/assets/releases/v1.2.3/manifest.json", cdn,
    ]);
    let (ok, log, _) = redirected(&signed_cdn, "200", "");
    assert!(ok, "{log}");
    assert_eq!(log.lines().collect::<Vec<_>>(), [
        "https://gizlet.cc/api/v1/os/releases/latest", "https://gizlet.cc/assets/releases/v1.2.3/manifest.json", signed_cdn.as_str(),
    ]);
    // Expired CDN token (HTTP 403) re-fetches a fresh redirect from gizlet.cc once and redacts token in logs.
    let (ok, log, stderr) = redirected(&signed_cdn, "403-then-200", &fresh_cdn);
    assert!(ok, "{log}\n{stderr}");
    assert_eq!(log.lines().collect::<Vec<_>>(), [
        "https://gizlet.cc/api/v1/os/releases/latest",
        "https://gizlet.cc/assets/releases/v1.2.3/manifest.json",
        signed_cdn.as_str(),
        "https://gizlet.cc/assets/releases/v1.2.3/manifest.json",
        fresh_cdn.as_str(),
    ]);
    assert!(!stderr.contains("1797242700-rand-0-0123456789abcdef"), "{stderr}");
    // Persistent 403 stops after one re-sign without looping.
    let (ok, log, stderr) = redirected(&signed_cdn, "403", "");
    assert!(!ok, "{log}");
    assert_eq!(log.lines().count(), 5, "{log}");
    assert!(!stderr.contains("1797242700-rand-0-0123456789abcdef"), "{stderr}");
    assert!(!redirected(cdn, "307", "").0);
    assert!(!redirected(&signed_cdn, "307", "").0);
    for bad in [
        cdn.replace("https:", "http:"), cdn.replace("v1.2.3", "v1.2.4"), cdn.replace("dl.", "user@dl."),
        cdn.replace("gizway.com", "gizway.com.invalid"), format!("{cdn}?"), format!("{cdn}#fragment"),
        format!("{signed_cdn}#fragment"), format!("{cdn}?token=a b"), format!("{cdn}?token=[1-2]"),
    ] {
        let (ok, log, _) = redirected(&bad, "200", "");
        assert!(!ok && log.lines().count() == 2, "{bad}: {log}");
    }

    // Local HTTP GIZLET_MIRROR exercises real reqwest Store API/image requests + curl downloads end-to-end.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let local_origin = format!("http://127.0.0.1:{port}");
    let http_seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = Arc::clone(&http_seen);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                continue;
            }
            let path = line.split_whitespace().nth(1).unwrap_or("").to_string();
            loop {
                let mut h = String::new();
                if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" || h == "\n" {
                    break;
                }
            }
            log.lock().unwrap().push(path.clone());
            let (status, content_type, body): (&str, &str, Vec<u8>) = if path.starts_with("/api/v1/gizlets/github.com/fixture/test/install?") {
                (
                    "200 OK",
                    "application/json",
                    r#"{"repo":"github.com/fixture/test","id":"dev.fixture.test","name":"Fixture","kind":"app","version":"1.0.0","tag":"v1.0.0","package":{"file":"fixture.gzl","target":"aarch64-unknown-linux-gnu","tier":"lite","url":"https://tokyo.test/assets/fixture.gzl","size":21,"sha256":"62c3bfd19c287e570ef0c3062a195961eb2ba198d61dbb2abaaf0629cbcb22ba"}}"#.as_bytes().to_vec(),
                )
            } else if path.starts_with("/api/v1/gizlets?") {
                ("200 OK", "application/json", br#"{"gizlets":[]}"#.to_vec())
            } else if path == "/assets/fixture.png" {
                ("200 OK", "image/png", b"\x89PNG\r\n\x1a\n".to_vec())
            } else {
                ("404 Not Found", "text/plain", b"not found".to_vec())
            };
            let mut stream = reader.into_inner();
            let head = format!("HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&body);
        }
    });

    fs::write(&requests, "").unwrap();
    let _ = fs::remove_dir_all(root.0.join("device/store/cache"));
    let mut site_cmd = Command::new(env!("CARGO_BIN_EXE_gizlet-cli"));
    env(site_cmd.args(["network", "site"]));
    let site_out = site_cmd.env("GIZLET_MIRROR", &local_origin).output().unwrap();
    assert!(site_out.status.success(), "{site_out:?}");
    assert_eq!(String::from_utf8(site_out.stdout).unwrap(), format!("{local_origin}\n"));

    let mut search_cmd = Command::new(env!("CARGO_BIN_EXE_gizlet-cli"));
    env(search_cmd.args(["store", "search", "fixture"]));
    let search_out = search_cmd.env("GIZLET_MIRROR", &local_origin).output().unwrap();
    assert!(search_out.status.success(), "{search_out:?}");

    let mut client_cmd = Command::new(std::env::current_exe().unwrap());
    env(client_cmd.args(["--exact", "first_party_clients_follow_the_device_site"])
        .env("GIZLET_TEST_SITE_CLIENT", "http")
        .env("GIZLET_TEST_EXPECTED_ORIGIN", &local_origin));
    let client_out = client_cmd.env("GIZLET_MIRROR", &local_origin).output().unwrap();
    assert!(client_out.status.success(), "{local_origin}: {client_out:?}");

    let seen_curl = fs::read_to_string(&requests).unwrap();
    assert!(!seen_curl.contains("223.5.5.5") && !seen_curl.contains("1.1.1.1") && !seen_curl.contains("doh.pub") && !seen_curl.contains("myip"), "{seen_curl}");
    for path in ["/api/v1/os/releases/latest", "/assets/releases/v1.2.3/manifest.json", "/assets/fixture.gzl"] {
        assert!(seen_curl.lines().any(|url| url.starts_with(&format!("{local_origin}{path}"))), "{seen_curl}");
    }
    let seen_http = http_seen.lock().unwrap().clone();
    for path in ["/api/v1/gizlets?", "/assets/fixture.png", "/api/v1/gizlets/github.com/fixture/test/install?"] {
        assert!(seen_http.iter().any(|p| p.starts_with(path)), "{seen_http:?}");
    }
}

fn current_profile(root: &std::path::Path) -> PathBuf {
    gizlet_base::profiles::Profiles::new(root.to_path_buf()).current_dir().unwrap()
}

#[test]
fn controlled_profile_checks_external_launches_and_switches() {
    use gizlet_base::{parental::Parental, profiles::Profiles};
    use std::io::Write;
    use std::process::Stdio;

    let root = TestDir(std::env::temp_dir().join(format!("gizlet-controlled-cli-{}", std::process::id())));
    let profiles = Profiles::new(root.0.clone());
    let parent = profiles.current().unwrap();
    let kid = profiles.create("Kid").unwrap();
    let allowed = "dev.gizlet.allowed";
    let blocked = "dev.gizlet.blocked";
    for id in [allowed, blocked] {
        place(&root.0, id, serde_json::json!({}));
    }
    let mut policy = Parental::default();
    policy.set_pin("2468").unwrap();
    policy.set_child(&kid.id, true);
    policy.set_allowed(&kid.id, allowed, true);
    policy.save(&Parental::path_in(&root.0)).unwrap();
    cli(&root.0, &["profile", "switch", &kid.id]);
    assert!(run(&root.0, allowed).status.success());
    for command in ["run", "start"] {
        let output = Command::new(env!("CARGO_BIN_EXE_gizlet-cli")).args([command, blocked]).env("GIZLET_PREFIX", &root.0).output().unwrap();
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("not allowed"));
    }
    let switch = |pin: Option<&str>| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_gizlet-cli"));
        cmd.env("GIZLET_PREFIX", &root.0).args(["profile", "switch", &parent.id]);
        if pin.is_some() { cmd.arg("--pin-stdin"); }
        let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        if let Some(pin) = pin {
            writeln!(child.stdin.take().unwrap(), "{pin}").unwrap();
        }
        child.wait_with_output().unwrap()
    };
    for pin in [None, Some(""), Some("1111")] {
        assert!(!switch(pin).status.success());
        assert_eq!(profiles.current_id().unwrap(), kid.id);
    }
    assert!(switch(Some("2468")).status.success());
    assert_eq!(profiles.current_id().unwrap(), parent.id);
    assert!(run(&root.0, blocked).status.success());
}

#[test]
fn shelf_worker_runs_app() {
    let root = std::env::temp_dir().join(format!("gizlet-desktop-launch-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let root = TestDir(root);
    // Schema 1, schema 1 left out, and schema 2 apps all launch.
    for (id, extra) in [
        ("dev.gizlet.desktop-test", serde_json::json!({ "schema": 1 })),
        ("dev.gizlet.desktop-noschema", serde_json::json!({})),
        ("dev.gizlet.desktop-v2", serde_json::json!({ "schema": 2, "kind": "app" })),
    ] {
        place(&root.0, id, extra);
        let child = run(&root.0, id);
        assert!(child.status.success(), "{id}: {child:?}");
        let saves = current_profile(&root.0).join("apps").join(id);
        assert_eq!(String::from_utf8(child.stdout).unwrap(), format!("{id}\n{}\n", saves.display()));
        assert!(saves.is_dir());
    }
    let shared = root.0.join("device/shared/dev.gizlet.desktop-test");
    fs::write(shared.join("media"), "kept").unwrap();
    // Another profile runs the same installed app with its own save folder.
    let first = current_profile(&root.0);
    cli(&root.0, &["profile", "create", "Ann"]);
    assert!(cli(&root.0, &["profile", "switch", "Ann"]).contains("switched to Ann"));
    let ann = current_profile(&root.0);
    assert_ne!(ann, first);
    assert_eq!(fs::read(shared.join("media")).unwrap(), b"kept");
    let id = "dev.gizlet.desktop-test";
    let child = run(&root.0, id);
    assert_eq!(String::from_utf8(child.stdout).unwrap(), format!("{id}\n{}\n", ann.join("apps").join(id).display()));
    assert!(cli(&root.0, &["profile", "list"]).lines().any(|l| l.ends_with("\tAnn\tcurrent")));
    // `GIZLET_MIRROR` is stripped from launched child apps.
    let mirror_id = "dev.gizlet.mirror-env";
    place(&root.0, mirror_id, serde_json::json!({ "schema": 2, "kind": "app" }));
    let mirror_entry = root.0.join("device/packages/apps").join(mirror_id).join("hello");
    fs::write(&mirror_entry, "#!/bin/sh\nprintf '%s' \"${GIZLET_MIRROR:-unset}\"\n").unwrap();
    fs::set_permissions(&mirror_entry, fs::Permissions::from_mode(0o755)).unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_gizlet-launcher"))
        .args(["run", mirror_id])
        .env("GIZLET_PREFIX", &root.0)
        .env("GIZLET_MIRROR", "http://127.0.0.1:8080")
        .output()
        .unwrap();
    assert!(child.status.success(), "{child:?}");
    assert_eq!(String::from_utf8(child.stdout).unwrap(), "unset");
    // A service is not started as an app.
    let id = "dev.gizlet.desktop-service";
    place(&root.0, id, serde_json::json!({ "schema": 2, "kind": "service" }));
    let child = run(&root.0, id);
    assert!(!child.status.success(), "{child:?}");
    assert!(child.stdout.is_empty());
    assert!(String::from_utf8_lossy(&child.stderr).contains("is a service, not an app"), "{child:?}");
}

/// What a service's unit runs: `gizlet service exec ID` prepares the
/// service's folders and replaces itself with its entry.
#[test]
fn service_exec_runs_the_entry_with_its_folders() {
    let root = std::env::temp_dir().join(format!("gizlet-desktop-service-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let root = TestDir(root);
    let id = "dev.gizlet.desktop-service";
    let dir = root.0.join("device/packages/services").join(id);
    fs::create_dir_all(&dir).unwrap();
    let manifest = serde_json::json!({
        "schema": 2,
        "kind": "service",
        "id": id,
        "name": "Desktop Service",
        "version": "1.0.0",
        "tier": "lite",
        "target": gizlet_packages::apps::device_target(),
        "entry": "serve",
        "settings": "settings",
    });
    fs::write(dir.join(gizlet_packages::apps::MANIFEST), manifest.to_string()).unwrap();
    let entry = dir.join("serve");
    fs::write(&entry, "#!/bin/sh\nprintf '%s\\n' \"$GIZLET_SERVICE_ID\" \"$GIZLET_SERVICE_DIR\" \"$GIZLET_STATE_DIR\" \"$GIZLET_RUNTIME_DIR\" \"$HOME\" \"$PWD\"\n").unwrap();
    fs::set_permissions(&entry, fs::Permissions::from_mode(0o755)).unwrap();
    let runtime = root.0.join("run").join(id);
    // The CLI runs it, and so does the launcher, whose Settings may register it.
    for program in [env!("CARGO_BIN_EXE_gizlet-cli"), env!("CARGO_BIN_EXE_gizlet-launcher")] {
        let child = Command::new(program)
            .args(["service", "exec", id])
            .env("GIZLET_PREFIX", &root.0)
            .env("RUNTIME_DIRECTORY", &runtime)
            .output()
            .unwrap();
        assert!(child.status.success(), "{program}: {child:?}");
        let dir = fs::canonicalize(&dir).unwrap();
        let state = fs::canonicalize(current_profile(&root.0).join("services").join(id)).unwrap();
        let runtime = fs::canonicalize(&runtime).unwrap();
        let lines: Vec<PathBuf> = String::from_utf8(child.stdout).unwrap().lines().map(|l| fs::canonicalize(l).unwrap_or_else(|_| PathBuf::from(l))).collect();
        assert_eq!(lines, [PathBuf::from(id), dir.clone(), state.clone(), runtime.clone(), state.clone(), dir], "{program}");
        for folder in [&state, &runtime] {
            assert_eq!(fs::metadata(folder).unwrap().permissions().mode() & 0o777, 0o700, "{}", folder.display());
        }
    }
    // `gizlet run` of a service runs its settings program like an app, with
    // the service's folders, and refuses a service made without one.
    let settings = dir.join("settings");
    fs::write(&settings, "#!/bin/sh\nprintf '%s\\n' \"$GIZLET_SERVICE_ID\" \"$GIZLET_STATE_DIR\" \"$GIZLET_LANG\" \"$GIZLET_SWAP_AB\" \"$PWD\"\n").unwrap();
    fs::set_permissions(&settings, fs::Permissions::from_mode(0o755)).unwrap();
    let child = run(&root.0, id);
    assert!(child.status.success(), "{child:?}");
    let state = fs::canonicalize(current_profile(&root.0).join("services").join(id)).unwrap();
    let lines: Vec<String> = String::from_utf8(child.stdout).unwrap().lines().map(String::from).collect();
    assert_eq!(lines[0], id);
    assert_eq!(fs::canonicalize(&lines[1]).unwrap(), state);
    assert!(["en", "zh-CN"].contains(&lines[2].as_str()) && ["0", "1"].contains(&lines[3].as_str()), "{lines:?}");
    assert_eq!(fs::canonicalize(&lines[4]).unwrap(), fs::canonicalize(&dir).unwrap());
    let mut without = manifest.clone();
    without.as_object_mut().unwrap().remove("settings");
    fs::write(dir.join(gizlet_packages::apps::MANIFEST), without.to_string()).unwrap();
    let child = run(&root.0, id);
    assert!(!child.status.success() && String::from_utf8_lossy(&child.stderr).contains("not compatible with this Gizlet OS"), "{child:?}");
    let child = Command::new(env!("CARGO_BIN_EXE_gizlet-cli")).args(["service", "exec", "dev.gizlet.none"]).env("GIZLET_PREFIX", &root.0).output().unwrap();
    assert!(!child.status.success() && String::from_utf8_lossy(&child.stderr).contains("not installed"), "{child:?}");
}

/// `gizlet input resolve` resolves `GIZLET_INPUT_CONFIG` and `GIZLET_SWAP_AB`
/// through `gizlet-device-input` as JSON (default/`--json`) or POSIX shell
/// `KEY=VALUE` lines (`--sh`) for engine-port launch scripts.
#[test]
fn input_resolve_cli_outputs_json_and_posix_shell_assignments() {
    let cli = env!("CARGO_BIN_EXE_gizlet-cli");

    // Defaults (no env vars): JSON default and --json match.
    let out = Command::new(cli).args(["input", "resolve"]).env_remove("GIZLET_INPUT_CONFIG").env_remove("GIZLET_SWAP_AB").output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let json_default: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json_default["version"], 1);
    assert_eq!(json_default["from_file"], false);
    assert_eq!(json_default["swap_ab"], false);
    assert_eq!(json_default["gamepad"]["a"], serde_json::json!(["east"]));
    assert_eq!(json_default["gamepad"]["b"], serde_json::json!(["south"]));

    let out_flag = Command::new(cli).args(["input", "resolve", "--json"]).env_remove("GIZLET_INPUT_CONFIG").env_remove("GIZLET_SWAP_AB").output().unwrap();
    assert!(out_flag.status.success(), "{out_flag:?}");
    assert_eq!(out_flag.stdout, out.stdout);

    // GIZLET_SWAP_AB=1 swaps controller A/B without touching keyboard keys.
    let swapped = Command::new(cli)
        .args(["input", "resolve", "--sh"])
        .env_remove("GIZLET_INPUT_CONFIG")
        .env("GIZLET_SWAP_AB", "1")
        .output()
        .unwrap();
    assert!(swapped.status.success(), "{swapped:?}");
    let sh_text = String::from_utf8(swapped.stdout).unwrap();
    assert!(sh_text.lines().any(|l| l == "GIZLET_SWAP_AB_RESOLVED=1"), "{sh_text}");
    assert!(sh_text.lines().any(|l| l == "GIZLET_GAMEPAD_A=south"), "{sh_text}");
    assert!(sh_text.lines().any(|l| l == "GIZLET_GAMEPAD_B=east"), "{sh_text}");
    assert!(sh_text.lines().any(|l| l == "GIZLET_KEYBOARD_A=Space,Enter,KeyK"), "{sh_text}");

    // Verify POSIX /bin/sh -eu can `eval` --sh output directly (as app/session scripts do).
    let eval_check = Command::new("/bin/sh")
        .args(["-eu", "-c", "eval \"$(\"$1\" input resolve --sh)\"; printf '%s|%s|%s|%s|%s\\n' \"$GIZLET_SWAP_AB_RESOLVED\" \"$GIZLET_GAMEPAD_A\" \"$GIZLET_GAMEPAD_B\" \"$GIZLET_DEADZONE_LEFT\" \"$GIZLET_KEYBOARD_L3\"", "sh", cli])
        .env_remove("GIZLET_INPUT_CONFIG")
        .env("GIZLET_SWAP_AB", "1")
        .output()
        .unwrap();
    assert!(eval_check.status.success(), "{eval_check:?}");
    assert_eq!(String::from_utf8(eval_check.stdout).unwrap(), "1|south|east|0.2|\n");

    // GIZLET_INPUT_CONFIG overrides GIZLET_SWAP_AB=1 per device-input rules.
    let dir = std::env::temp_dir().join(format!("gizlet-input-resolve-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let dir = TestDir(dir);
    let cfg_path = dir.0.join("input.json");
    fs::write(
        &cfg_path,
        r#"{"version":1,"gamepad":{"a":["east"],"b":["south","west"]},"sticks":{"left":{"deadzone":0.35}}}"#,
    )
    .unwrap();
    let from_file = Command::new(cli)
        .args(["input", "resolve", "--sh"])
        .env("GIZLET_INPUT_CONFIG", &cfg_path)
        .env("GIZLET_SWAP_AB", "1")
        .output()
        .unwrap();
    assert!(from_file.status.success(), "{from_file:?}");
    let sh_file = String::from_utf8(from_file.stdout).unwrap();
    assert!(sh_file.lines().any(|l| l == "GIZLET_INPUT_FROM_FILE=1"), "{sh_file}");
    assert!(sh_file.lines().any(|l| l == "GIZLET_SWAP_AB_RESOLVED=0"), "{sh_file}");
    assert!(sh_file.lines().any(|l| l == "GIZLET_GAMEPAD_A=east"), "{sh_file}");
    assert!(sh_file.lines().any(|l| l == "GIZLET_GAMEPAD_B=south,west"), "{sh_file}");
    assert!(sh_file.lines().any(|l| l == "GIZLET_DEADZONE_LEFT=0.35"), "{sh_file}");

    // Bad arguments exit with status 2 and print usage.
    for bad in [&["input"][..], &["input", "other"], &["input", "resolve", "--bogus"], &["input", "resolve", "--json", "--sh"]] {
        let out = Command::new(cli).args(bad).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{bad:?}: {out:?}");
        assert!(String::from_utf8_lossy(&out.stderr).contains("usage: gizlet input resolve"), "{bad:?}: {out:?}");
    }
}

