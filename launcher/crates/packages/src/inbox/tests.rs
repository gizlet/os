use super::*;
use crate::services::tests::{library, Units};
use crate::testing::{manifest_v, package};
use gizlet_base::testing::temp;
use std::cell::RefCell;
use std::sync::{Arc, Mutex};

const LIVE: &str = "io.gizlet.live";
const HELLO: &str = "io.gizlet.hello";
const SYNC: &str = "io.gizlet.sync";
const REPO: &str = "github.com/gizlet/live";

/// A data root whose services run under the test stand-in for systemd, and its inbox.
struct Card {
    dir: PathBuf,
    library: Library,
    units: Arc<Mutex<Units>>,
}

impl Card {
    fn new(name: &str) -> Card {
        let dir = temp(&format!("inbox-{name}"));
        let (library, units) = library(&dir);
        fs::create_dir_all(dir.join("prefix/device/inbox")).unwrap();
        Card { dir, library, units }
    }

    fn prefix(&self) -> PathBuf {
        self.dir.join("prefix")
    }

    fn inbox(&self) -> PathBuf {
        dir(&self.prefix())
    }

    /// A package of `id` at `version` as `kind`, built for `target`, as bytes.
    fn package(&self, id: &str, version: &str, kind: &str, target: &str, tier: &str) -> Vec<u8> {
        let work = self.dir.join(format!("pkg-{id}-{version}-{target}-{tier}"));
        fs::create_dir_all(&work).unwrap();
        let mut manifest: Value = serde_json::from_str(&manifest_v(id, Some(2), Some(kind))).unwrap();
        manifest["version"] = version.into();
        manifest["target"] = target.into();
        manifest["tier"] = tier.into();
        fs::read(package(&work, &manifest.to_string(), &[])).unwrap()
    }

    /// Puts `bytes` in the inbox as `name` and returns the install change for it.
    fn stage(&self, name: &str, id: &str, version: &str, kind: &str, bytes: &[u8]) -> Value {
        fs::write(self.inbox().join(name), bytes).unwrap();
        serde_json::json!({ "op": "install", "file": name, "id": id, "version": version, "kind": kind,
            "size": bytes.len(), "sha256": crate::store::sha256_hex(bytes) })
    }

    fn app(&self, id: &str, version: &str) -> Vec<u8> {
        self.package(id, version, "app", &apps::device_target(), "lite")
    }

    fn plan(&self, id: &str, changes: Vec<Value>) {
        let plan = serde_json::json!({ "schema": 1, "id": id, "from": "Gizlet for macOS 0.2.0", "created": "2026-12-07T09:30:12Z", "changes": changes });
        fs::write(self.inbox().join(PLAN), serde_json::to_vec_pretty(&plan).unwrap()).unwrap();
    }

    fn apply(&self, system: &dyn SystemUpdates) -> Applied {
        apply(&self.library, system, &mut |_| {}).unwrap()
    }

    fn results(&self) -> Results {
        read_results(&self.inbox()).expect("results.json")
    }

    /// The inbox's entries, sorted.
    fn entries(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.inbox()).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    /// The boot profile's folder.
    fn profile(&self) -> PathBuf {
        let profiles = gizlet_base::profiles::Profiles::new(self.prefix());
        profiles.dir().join(profiles.next_id().unwrap())
    }

    /// Whether the boot profile has a stars file, as earlier versions left one for Home.
    fn stars_file(&self) -> bool {
        stars_path(&self.profile()).exists()
    }
}

impl Drop for Card {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// Stands in for the OTA staging: records what it was asked and answers as told.
struct FakeSystem {
    asked: RefCell<Vec<(PathBuf, String)>>,
    answer: Result<Staged, Failure>,
}

impl FakeSystem {
    fn answering(answer: Result<Staged, Failure>) -> FakeSystem {
        FakeSystem { asked: RefCell::new(Vec::new()), answer }
    }
}

impl SystemUpdates for FakeSystem {
    fn stage(&self, dir: &Path, tag: &str) -> Result<Staged, Failure> {
        assert!(dir.join("manifest.json").is_file(), "the update's folder is still there while it is staged");
        self.asked.borrow_mut().push((dir.to_path_buf(), tag.into()));
        self.answer.clone()
    }
}

fn staged() -> FakeSystem {
    FakeSystem::answering(Ok(Staged::Staged))
}

fn statuses(results: &Results) -> Vec<(String, Status, Option<Code>)> {
    results.results.iter().map(|o| (format!("{} {}", o.op, o.id.as_deref().or(o.tag.as_deref()).unwrap_or("")), o.status, o.code)).collect()
}

#[test]
fn reads_a_plan_as_the_desktops_write_it() {
    let sha = "a".repeat(64);
    let text = format!(r#"{{
        "schema": 1, "id": "20261207T093012Z-7f3a", "from": "Gizlet for macOS 0.2.0", "created": "2026-12-07T09:30:12Z",
        "changes": [
            {{ "op": "uninstall", "id": "io.gizlet.hello", "kind": "app" }},
            {{ "op": "install", "file": "io.gizlet.live-0.9.1-aarch64-unknown-linux-gnu-lite.gzl",
              "id": "io.gizlet.live", "version": "0.9.1", "kind": "app", "size": 43201856, "sha256": "{sha}",
              "repo": "github.com/gizlet/live", "repository_id": 901234567, "channel": "stable", "favorite": true }},
            {{ "op": "install", "file": "local.gzl", "id": "io.gizlet.local", "version": "1.0", "kind": "service", "size": 5, "sha256": "{sha}" }},
            {{ "op": "system", "tag": "v0.5.1", "dir": "system-v0.5.1" }},
            {{ "op": "install", "file": "half.gzl", "id": "io.gizlet.half", "version": "1", "kind": "app", "size": 5, "sha256": "{sha}", "repo": "github.com/a/b" }},
            {{ "op": "install", "file": "../escape.gzl", "id": "io.gizlet.escape", "version": "1", "kind": "app", "size": 5, "sha256": "{sha}" }},
            {{ "op": "install", "file": "upper.gzl", "id": "io.gizlet.upper", "version": "1", "kind": "app", "size": 5, "sha256": "{}" }},
            {{ "op": "system", "tag": "v0.5.1", "dir": "../system-v0.5.1" }},
            {{ "op": "rename", "id": "io.gizlet.hello" }},
            {{ "op": "uninstall", "id": "io.gizlet.hello" }}
        ]
    }}"#, "A".repeat(64));
    let Pending::Plan(plan) = parse_plan(text.as_bytes()) else { panic!("the plan reads") };
    assert_eq!((plan.id.as_str(), plan.from.as_str(), plan.created.as_deref()), ("20261207T093012Z-7f3a", "Gizlet for macOS 0.2.0", Some("2026-12-07T09:30:12Z")));
    assert_eq!(plan.changes[0], Change::Uninstall { id: HELLO.into(), kind: Kind::App });
    assert_eq!(plan.changes[1], Change::Install(Install {
        file: "io.gizlet.live-0.9.1-aarch64-unknown-linux-gnu-lite.gzl".into(), id: LIVE.into(), version: "0.9.1".into(), kind: Kind::App,
        size: 43201856, sha256: sha.clone(), favorite: true,
        source: Some(Source { repo: REPO.into(), repository_id: 901234567, channel: Channel::Stable }),
        assets: Vec::new(),
    }));
    let Change::Install(local) = &plan.changes[2] else { panic!() };
    assert_eq!((local.kind, local.source.is_none(), local.favorite), (Kind::Service, true, false), "a local file, without a favorite");
    assert_eq!(plan.changes[3], Change::System { tag: "v0.5.1".into(), dir: "system-v0.5.1".into() });
    // Each change this handheld cannot read is rejected on its own; the others still run.
    for (i, why) in [(4, "come together"), (5, "not a package"), (6, "sha256"), (7, "not a system update"), (8, "cannot"), (9, "no kind")] {
        match &plan.changes[i] {
            Change::Invalid { message, .. } => assert!(message.contains(why), "change {i}: {message}"),
            other => panic!("change {i} reads as {other:?}"),
        }
    }
    assert_eq!(plan.changes[8].op(), "rename");
    assert_eq!(plan.changes[8].id(), Some(HELLO));
    assert_eq!(plan.changes.iter().filter_map(Change::entry).collect::<Vec<_>>(),
               ["io.gizlet.live-0.9.1-aarch64-unknown-linux-gnu-lite.gzl", "local.gzl", "system-v0.5.1"]);

    assert!(matches!(parse_plan(br#"{"schema": 2, "id": "x-2", "changes": []}"#), Pending::Plan(_)));
    assert!(matches!(parse_plan(br#"{"schema": 3, "id": "x-3", "changes": []}"#), Pending::Plan(_)));
    assert_eq!(parse_plan(br#"{"schema": 4, "id": "x-4", "changes": []}"#), Pending::Newer { id: "x-4".into(), schema: 4 });
    for bad in [&b"not json"[..], b"[]", br#"{"id": "x", "changes": []}"#, br#"{"schema": 1, "changes": []}"#, br#"{"schema": 1, "id": "x"}"#, br#"{"schema": 1, "id": "../x", "changes": []}"#] {
        assert!(matches!(parse_plan(bad), Pending::Unreadable(_)), "{}", String::from_utf8_lossy(bad));
    }
}

#[test]
fn reads_hosted_gizlets_in_a_plan() {
    let sha = "b".repeat(64);
    let text = format!(r#"{{
        "schema": 1, "id": "20261208T010203Z-hosted", "from": "Gizlet for Windows 0.3.0",
        "changes": [
            {{ "op": "install", "file": "snail.gzl", "id": "io.gizlet.rocket-snail", "version": "0.2.0-dev.9", "kind": "app", "size": 9, "sha256": "{sha}",
              "repo": "gizlet.io/idy/rocket-snail", "repository_id": 1000000000042, "channel": "dev" }},
            {{ "op": "install", "file": "cased.gzl", "id": "io.gizlet.cased", "version": "1", "kind": "app", "size": 9, "sha256": "{sha}",
              "repo": "gizlet.io/Idy/Rocket-Snail", "repository_id": 1000000000043, "channel": "stable" }},
            {{ "op": "install", "file": "mirror.gzl", "id": "io.gizlet.mirror", "version": "1", "kind": "app", "size": 9, "sha256": "{sha}",
              "repo": "gizlet.cc/idy/rocket-snail", "repository_id": 1000000000044, "channel": "stable" }}
        ]
    }}"#);
    let Pending::Plan(plan) = parse_plan(text.as_bytes()) else { panic!("the plan reads") };
    let Change::Install(install) = &plan.changes[0] else { panic!("{:?}", plan.changes[0]) };
    assert_eq!(install.source, Some(Source { repo: "gizlet.io/idy/rocket-snail".into(), repository_id: 1_000_000_000_042, channel: Channel::Dev }));
    // A key is always lower case and always gizlet.io, whichever site the desktop used.
    for i in [1, 2] {
        match &plan.changes[i] {
            Change::Invalid { message, .. } => assert!(message.contains("hosted gizlet"), "change {i}: {message}"),
            other => panic!("change {i} reads as {other:?}"),
        }
    }
}

#[test]
fn applies_uninstalls_installs_and_a_system_update_in_order() {
    let card = Card::new("order");
    let hello = card.app(HELLO, "0.1.0");
    fs::write(card.dir.join("hello.gzl"), &hello).unwrap();
    card.library.install(&card.dir.join("hello.gzl")).unwrap();
    fs::create_dir_all(card.library.saves(HELLO)).unwrap();
    fs::write(card.library.saves(HELLO).join("save"), "kept").unwrap();

    let live_bytes = card.app(LIVE, "0.9.1");
    let mut live = card.stage("io.gizlet.live-0.9.1-aarch64-unknown-linux-gnu-lite.gzl", LIVE, "0.9.1", "app", &live_bytes);
    live["repo"] = REPO.into();
    live["repository_id"] = 901234567.into();
    live["channel"] = "dev".into();
    live["favorite"] = true.into();
    let sync_bytes = card.package(SYNC, "1.0.3", "service", &apps::device_target(), "lite");
    let mut sync = card.stage("io.gizlet.sync-1.0.3.gzl", SYNC, "1.0.3", "service", &sync_bytes);
    sync["favorite"] = true.into();
    fs::create_dir_all(card.inbox().join("system-v0.5.1/runtime")).unwrap();
    fs::write(card.inbox().join("system-v0.5.1/manifest.json"), "{}").unwrap();
    card.plan("20261207T093012Z-7f3a", vec![
        serde_json::json!({ "op": "uninstall", "id": HELLO, "kind": "app" }),
        live,
        sync,
        serde_json::json!({ "op": "system", "tag": "v0.5.1", "dir": "system-v0.5.1" }),
    ]);
    let system = staged();
    let mut seen = Vec::new();
    let applied = apply(&card.library, &system, &mut |outcome| seen.push(outcome.line())).unwrap();
    assert_eq!(seen, [
        "uninstall io.gizlet.hello: done",
        "install io.gizlet.live 0.9.1: done",
        "install io.gizlet.sync 1.0.3: done",
        "system v0.5.1: done",
    ]);
    assert_eq!((applied.done, applied.rejected, applied.deferred, applied.finished), (4, 0, 0, true));
    assert_eq!(system.asked.borrow().as_slice(), [(card.inbox().join("system-v0.5.1"), "v0.5.1".to_string())]);

    // The uninstalled app is gone and its saves stay; the Store package is recorded as the Store's.
    assert!(card.library.get(HELLO).is_err());
    assert_eq!(fs::read_to_string(card.library.saves(HELLO).join("save")).unwrap(), "kept");
    let store = Store::new(&card.library);
    let origin = store.origin(LIVE).expect("the Store's origin");
    assert_eq!((origin.repo.as_str(), origin.repository_id, origin.version.as_str(), origin.channel), (REPO, Some(901234567), "0.9.1", Channel::Dev));
    assert_eq!(origin.sha256, crate::store::sha256_hex(&live_bytes));
    assert!(store.origin(SYNC).is_none(), "a local file has no origin");
    // The service runs and starts at boot. Their `favorite` stars nothing: Home orders itself.
    assert!(card.units.lock().unwrap().active.contains(&crate::services::unit_name(SYNC)));
    assert!(card.library.enabled().contains(SYNC));
    assert!(!card.stars_file(), "favorite installs succeed without writing inbox-stars");
    assert!(!gizlet_base::settings::settings_path(&card.profile()).exists(), "the Launcher alone writes its settings");

    // Every change is recorded; the plan and its files are gone.
    let results = card.results();
    assert_eq!((results.schema, results.plan.as_str(), results.from.as_str()), (1, "20261207T093012Z-7f3a", "Gizlet for macOS 0.2.0"));
    assert!(results.finished.is_some());
    assert_eq!(card.entries(), [RESULTS]);
    let written: Value = serde_json::from_slice(&fs::read(card.inbox().join(RESULTS)).unwrap()).unwrap();
    assert_eq!(written["results"][1], serde_json::json!({ "op": "install", "id": LIVE, "version": "0.9.1", "status": "done", "at": written["results"][1]["at"] }));
    assert_eq!(written["results"][3]["tag"], "v0.5.1");
    assert!(written["results"][3].get("id").is_none());
    // The handheld says what it is now, and the names stay for Settings.
    assert!(info_path(&card.prefix()).is_file());
    let state = state(&card.prefix());
    assert_eq!(state.pending, Pending::Nothing);
    assert!(state.this_boot && !state.applying);
    assert_eq!(state.name(HELLO, "zh-CN"), "你好", "the name of what was uninstalled");
    assert_eq!(state.name(SYNC, "en"), "Hello");
    assert_eq!(state.name("io.gizlet.unknown", "en"), "io.gizlet.unknown");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(card.inbox().join(RESULTS)).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::metadata(info_path(&card.prefix())).unwrap().permissions().mode() & 0o777, 0o644);
    }
}

fn store_change(mut change: Value, repo: &str, repository_id: u64) -> Value {
    change["repo"] = repo.into();
    change["repository_id"] = repository_id.into();
    change["channel"] = "stable".into();
    change
}

#[test]
fn rejects_what_gizlet_install_refuses() {
    let card = Card::new("reject");
    let gnu = apps::device_target();
    let good = card.app("io.gizlet.good", "1.0.0");
    let mut tampered = card.stage("tampered.gzl", "io.gizlet.good", "1.0.0", "app", &good);
    tampered["sha256"] = "0".repeat(64).into();
    let mut short = card.stage("short.gzl", "io.gizlet.good", "1.0.0", "app", &good);
    short["size"] = (good.len() + 1).into();
    let other_id = card.stage("other-id.gzl", "io.gizlet.claimed", "1.0.0", "app", &good);
    let x86 = card.stage("x86.gzl", "io.gizlet.x86", "1.0.0", "app", &card.package("io.gizlet.x86", "1.0.0", "app", "x86_64-unknown-linux-gnu", "lite"));
    let full = card.stage("full.gzl", "io.gizlet.full", "1.0.0", "app", &card.package("io.gizlet.full", "1.0.0", "app", &gnu, "full"));
    let kind = card.stage("kind.gzl", "io.gizlet.good", "1.0.0", "service", &good);
    let mut missing = card.stage("missing.gzl", "io.gizlet.good", "1.0.0", "app", &good);
    missing["file"] = "gone.gzl".into();
    let damaged = card.stage("damaged.gzl", "io.gizlet.good", "1.0.0", "app", b"not a zip");
    card.plan("20261207T100000Z-0001", vec![
        tampered, short, other_id, x86, full, kind, missing, damaged,
        serde_json::json!({ "op": "system", "tag": "v0.5.1", "dir": "system-v0.5.1" }),
        serde_json::json!({ "op": "teleport" }),
    ]);
    let applied = card.apply(&staged());
    assert_eq!((applied.done, applied.rejected, applied.deferred, applied.finished), (0, 10, 0, true));
    let codes: Vec<Option<Code>> = card.results().results.iter().map(|o| o.code).collect();
    use Code::*;
    assert_eq!(codes, [Checksum, Checksum, Id, Target, Tier, Invalid, Missing, Invalid, Missing, Invalid].map(Some));
    assert!(card.results().results.iter().all(|o| o.status == Status::Rejected && o.message.is_some()));
    // Nothing was installed, and nothing is left in the inbox.
    for id in ["io.gizlet.good", "io.gizlet.claimed", "io.gizlet.x86", "io.gizlet.full"] {
        assert!(card.library.get(id).is_err(), "{id} is not installed");
    }
    assert_eq!(card.entries(), [RESULTS]);
}

/// A Store package replaces what has its ID, from a file, another repository or a new repository at
/// a renamed one's path, and is recorded over what was recorded; every profile keeps its saves.
#[test]
fn store_packages_replace_what_another_repository_or_a_file_installed() {
    let card = Card::new("replace");
    fs::write(card.dir.join("file.gzl"), card.app("io.gizlet.file", "1.0.0")).unwrap();
    card.library.install(&card.dir.join("file.gzl")).unwrap();
    let store = Store::new(&card.library);
    let theirs = card.app("io.gizlet.theirs", "1.0.0");
    fs::write(card.dir.join("theirs.gzl"), &theirs).unwrap();
    let source = LocalSource { repo: "github.com/them/theirs", repository_id: 7, version: "1.0.0", sha256: &crate::store::sha256_hex(&theirs), channel: Channel::Dev };
    store.install_local(&card.library, &card.dir.join("theirs.gzl"), "io.gizlet.theirs", Kind::App, Some(source)).unwrap();
    fs::create_dir_all(card.library.saves("io.gizlet.theirs")).unwrap();
    fs::write(card.library.saves("io.gizlet.theirs").join("save.dat"), b"theirs").unwrap();

    let over_file = store_change(card.stage("over-file.gzl", "io.gizlet.file", "1.1.0", "app", &card.app("io.gizlet.file", "1.1.0")), "github.com/a/file", 1);
    let other_repo = store_change(card.stage("other-repo.gzl", "io.gizlet.theirs", "1.1.0", "app", &card.app("io.gizlet.theirs", "1.1.0")), "github.com/me/theirs", 8);
    let renamed = store_change(card.stage("renamed.gzl", "io.gizlet.theirs", "1.2.0", "app", &card.app("io.gizlet.theirs", "1.2.0")), "github.com/them/theirs", 9);
    card.plan("20261207T100000Z-0002", vec![over_file, other_repo, renamed]);
    let applied = card.apply(&staged());
    assert_eq!((applied.done, applied.rejected, applied.deferred, applied.finished), (3, 0, 0, true));
    assert!(card.results().results.iter().all(|o| o.status == Status::Done && o.code.is_none()));
    assert_eq!(card.library.get("io.gizlet.file").unwrap().manifest.version, "1.1.0");
    let file = store.origin("io.gizlet.file").unwrap();
    assert_eq!((file.repo.as_str(), file.repository_id, file.version.as_str()), ("github.com/a/file", Some(1), "1.1.0"));
    assert_eq!(card.library.get("io.gizlet.theirs").unwrap().manifest.version, "1.2.0");
    let theirs = store.origin("io.gizlet.theirs").unwrap();
    assert_eq!((theirs.repo.as_str(), theirs.repository_id, theirs.version.as_str(), theirs.channel), ("github.com/them/theirs", Some(9), "1.2.0", Channel::Stable));
    assert_eq!(fs::read(card.library.saves("io.gizlet.theirs").join("save.dat")).unwrap(), b"theirs");
    assert_eq!(card.entries(), [RESULTS]);
}

#[test]
fn updates_from_the_same_repository_and_files_replace_store_installs() {
    let card = Card::new("update");
    let store = Store::new(&card.library);
    let first = card.app(LIVE, "0.9.0");
    fs::write(card.dir.join("first.gzl"), &first).unwrap();
    let sum = crate::store::sha256_hex(&first);
    store.install_local(&card.library, &card.dir.join("first.gzl"), LIVE, Kind::App,
        Some(LocalSource { repo: REPO, repository_id: 5, version: "0.9.0", sha256: &sum, channel: Channel::Stable })).unwrap();
    let mut update = card.stage("update.gzl", LIVE, "0.9.1", "app", &card.app(LIVE, "0.9.1"));
    update["repo"] = REPO.into();
    update["repository_id"] = 5.into();
    update["channel"] = "stable".into();
    card.plan("p-1", vec![update]);
    assert_eq!(card.apply(&staged()).done, 1);
    assert_eq!(card.library.get(LIVE).unwrap().manifest.version, "0.9.1");
    assert_eq!(store.origin(LIVE).unwrap().version, "0.9.1");
    assert!(!card.stars_file(), "not starred unless asked");
    // A .gzl file replaces it, as `gizlet install` does, and the Store no longer updates it.
    let file = card.stage("file.gzl", LIVE, "1.0.0", "app", &card.app(LIVE, "1.0.0"));
    card.plan("p-2", vec![file]);
    assert_eq!(card.apply(&staged()).done, 1);
    assert_eq!(card.library.get(LIVE).unwrap().manifest.version, "1.0.0");
    assert!(store.origin(LIVE).is_none());
    assert_eq!(card.results().plan, "p-2", "only the latest plan's results stay");
    assert_eq!(card.results().results.len(), 1);
}

#[test]
fn favorite_flag_in_install_plan_is_accepted_without_touching_profile_stars() {
    let card = Card::new("favorite-compat");
    // Even if the profile's launcher folder is unavailable, a desktop plan with `favorite: true`
    // completes cleanly because Home no longer uses stars.
    let launcher = card.profile().join("launcher");
    let _ = fs::remove_dir_all(&launcher);
    fs::write(&launcher, "not a folder").unwrap();
    let mut live = card.stage("live.gzl", LIVE, "0.9.1", "app", &card.app(LIVE, "0.9.1"));
    live["favorite"] = true.into();
    let hello = card.stage("hello.gzl", HELLO, "0.1.0", "app", &card.app(HELLO, "0.1.0"));
    card.plan("p-fav-compat", vec![live, hello]);
    let applied = apply(&card.library, &staged(), &mut |_| {}).unwrap();
    assert_eq!((applied.done, applied.rejected, applied.deferred, applied.finished), (2, 0, 0, true));
    assert_eq!(card.library.get(LIVE).unwrap().manifest.version, "0.9.1");
    let results = card.results();
    assert_eq!(statuses(&results), [
        (format!("install {LIVE}"), Status::Done, None),
        (format!("install {HELLO}"), Status::Done, None),
    ]);
    assert_eq!((results.count(Status::Done), results.unstarred()), (2, 0));
    assert_eq!(card.entries(), [RESULTS], "its file goes with the plan, as for any finished change");
}

#[test]
fn a_running_app_waits_for_the_next_boot() {
    let card = Card::new("running");
    fs::write(card.dir.join("live.gzl"), card.app(LIVE, "0.9.0")).unwrap();
    card.library.install(&card.dir.join("live.gzl")).unwrap();
    fs::write(card.dir.join("hello.gzl"), card.app(HELLO, "0.1.0")).unwrap();
    card.library.install(&card.dir.join("hello.gzl")).unwrap();
    let update = card.stage("live-0.9.1.gzl", LIVE, "0.9.1", "app", &card.app(LIVE, "0.9.1"));
    card.plan("p-running", vec![update, serde_json::json!({ "op": "uninstall", "id": HELLO, "kind": "app" })]);
    {
        let _running = card.library.open_for_run(LIVE).unwrap();
        let applied = card.apply(&staged());
        assert_eq!((applied.done, applied.deferred, applied.finished), (1, 1, false));
        let results = card.results();
        assert_eq!(statuses(&results), [
            (format!("install {LIVE}"), Status::Deferred, Some(Code::Running)),
            (format!("uninstall {HELLO}"), Status::Done, None),
        ]);
        assert!(results.finished.is_none());
        // The plan and the deferred package stay for the next boot.
        assert_eq!(card.entries(), ["live-0.9.1.gzl", PLAN, RESULTS]);
        assert_eq!(card.library.get(LIVE).unwrap().manifest.version, "0.9.0");
    }
    // The next boot makes it, and leaves the finished change alone.
    let applied = card.apply(&staged());
    assert_eq!((applied.done, applied.earlier, applied.deferred, applied.finished), (1, 1, 0, true));
    assert_eq!(card.library.get(LIVE).unwrap().manifest.version, "0.9.1");
    assert_eq!(statuses(&card.results()).iter().map(|s| s.1).collect::<Vec<_>>(), [Status::Done, Status::Done]);
    assert_eq!(card.entries(), [RESULTS]);
}

#[test]
fn an_open_service_settings_program_defers_its_update_and_uninstall() {
    let card = Card::new("settings-open");
    let service = card.package(SYNC, "1.0.0", "service", &apps::device_target(), "lite");
    fs::write(card.dir.join("sync.gzl"), &service).unwrap();
    card.library.install(&card.dir.join("sync.gzl")).unwrap();
    card.plan("p-svc", vec![serde_json::json!({ "op": "uninstall", "id": SYNC, "kind": "service" })]);
    let open = card.library.open_settings(SYNC).unwrap();
    assert_eq!(card.apply(&staged()).deferred, 1);
    assert!(card.library.is_service(SYNC));
    drop(open);
    assert_eq!(card.apply(&staged()).done, 1);
    assert!(!card.library.is_service(SYNC));
    assert!(!card.units.lock().unwrap().text.contains_key(&crate::services::unit_name(SYNC)), "its unit is gone");
}

#[test]
fn an_apply_cut_short_goes_on_where_it_stopped() {
    let card = Card::new("resume");
    let a = card.stage("a.gzl", "io.gizlet.a", "1.0.0", "app", &card.app("io.gizlet.a", "1.0.0"));
    let b = card.stage("b.gzl", "io.gizlet.b", "1.0.0", "app", &card.app("io.gizlet.b", "1.0.0"));
    card.plan("p-resume", vec![a, b]);
    // Power was lost after the first change was recorded, before its file was deleted.
    fs::write(card.dir.join("a.gzl"), card.app("io.gizlet.a", "1.0.0")).unwrap();
    card.library.install(&card.dir.join("a.gzl")).unwrap();
    let earlier = Results {
        schema: 1, plan: "p-resume".into(), from: "Gizlet for macOS 0.2.0".into(), started: "2026-12-07T09:41:02Z".into(), finished: None,
        results: vec![Outcome { op: "install".into(), id: Some("io.gizlet.a".into()), asset: None, version: Some("1.0.0".into()), tag: None, status: Status::Done, code: None, message: None, at: "2026-12-07T09:41:10Z".into() }],
    };
    write_results(&card.inbox(), &earlier).unwrap();
    let mut seen = Vec::new();
    let applied = apply(&card.library, &staged(), &mut |outcome| seen.push(outcome.line())).unwrap();
    assert_eq!(seen, ["install io.gizlet.b 1.0.0: done"]);
    assert_eq!((applied.earlier, applied.done, applied.finished), (1, 1, true));
    let results = card.results();
    assert_eq!(results.started, "2026-12-07T09:41:02Z", "the same apply, started at the earlier boot");
    assert_eq!(results.results[0], earlier.results[0]);
    assert_eq!(card.entries(), [RESULTS]);

    // Results of another plan, or ones that do not match this plan's changes, are started afresh.
    let c = card.stage("c.gzl", "io.gizlet.c", "1.0.0", "app", &card.app("io.gizlet.c", "1.0.0"));
    card.plan("p-next", vec![c]);
    let mut mismatched = earlier.clone();
    mismatched.plan = "p-next".into();
    write_results(&card.inbox(), &mismatched).unwrap();
    let applied = card.apply(&staged());
    assert_eq!((applied.earlier, applied.done), (0, 1));
    assert_eq!(card.results().results.len(), 1);
    assert_eq!(card.results().results[0].id.as_deref(), Some("io.gizlet.c"));
}

#[test]
fn an_uninstall_cut_short_or_already_done_finishes() {
    let card = Card::new("uninstall");
    fs::write(card.dir.join("svc.gzl"), card.package(SYNC, "1.0.0", "service", &apps::device_target(), "lite")).unwrap();
    card.library.install(&card.dir.join("svc.gzl")).unwrap();
    card.plan("p-un", vec![
        serde_json::json!({ "op": "uninstall", "id": HELLO, "kind": "app" }),
        serde_json::json!({ "op": "uninstall", "id": SYNC, "kind": "app" }),
    ]);
    card.apply(&staged());
    let results = card.results();
    assert_eq!(statuses(&results), [
        (format!("uninstall {HELLO}"), Status::Done, None),
        (format!("uninstall {SYNC}"), Status::Rejected, Some(Code::Invalid)),
    ]);
    assert!(results.results[0].message.as_deref().unwrap().contains("not installed"));
    assert!(card.library.is_service(SYNC), "a service is not removed as an app");
}

#[test]
fn leftovers_are_deleted_and_named_entries_kept() {
    let card = Card::new("clean");
    let inbox = card.inbox();
    // A desktop write cut short: no plan, only parts and strays.
    for name in [".io.gizlet.live-0.9.1.gzl.part", "stray.gzl", "plan.json.new"] {
        fs::write(inbox.join(name), "x").unwrap();
    }
    fs::create_dir_all(inbox.join("system-v9.9.9/runtime")).unwrap();
    fs::write(inbox.join("system-v9.9.9/runtime/gizlet-runtime-1.sqfs"), "x").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(card.prefix().join("device"), inbox.join("link")).unwrap();
    fs::write(inbox.join(RESULTS), "{}").unwrap();
    assert_eq!(card.apply(&staged()), Applied::default());
    assert_eq!(card.entries(), [RESULTS], "results stay");
    assert!(card.prefix().join("device/inbox").is_dir(), "a link is removed, never followed");

    // With a plan: what it names stays until its turn, everything else goes first.
    let keep = card.stage("keep.gzl", "io.gizlet.keep", "1.0.0", "app", &card.app("io.gizlet.keep", "1.0.0"));
    fs::write(inbox.join("stray.gzl"), "x").unwrap();
    fs::create_dir_all(inbox.join("system-v0.5.1")).unwrap();
    fs::write(inbox.join("system-v0.5.1/manifest.json"), "{}").unwrap();
    card.plan("p-clean", vec![keep.clone(), serde_json::json!({ "op": "system", "tag": "v0.5.1", "dir": "system-v0.5.1" })]);
    let system = FakeSystem::answering(Err(Failure::deferred(Code::Failed, "Restart to finish the pending update")));
    let applied = card.apply(&system);
    assert_eq!((applied.done, applied.deferred), (1, 1));
    assert_eq!(card.entries(), [PLAN, RESULTS, "system-v0.5.1"], "the deferred update's folder stays, the rest goes");
}

#[test]
fn system_updates_are_rejected_or_wait_as_the_staging_says() {
    let card = Card::new("system");
    let inbox = card.inbox();
    let plan = |card: &Card, id: &str| {
        fs::create_dir_all(inbox.join("system-v0.5.1")).unwrap();
        fs::write(inbox.join("system-v0.5.1/manifest.json"), "{}").unwrap();
        card.plan(id, vec![serde_json::json!({ "op": "system", "tag": "v0.5.1", "dir": "system-v0.5.1" })]);
    };
    plan(&card, "p-sig");
    card.apply(&FakeSystem::answering(Err(Failure::rejected(Code::Signature, "the update's signature does not verify"))));
    assert_eq!(statuses(&card.results()), [("system v0.5.1".to_string(), Status::Rejected, Some(Code::Signature))]);
    assert_eq!(card.entries(), [RESULTS]);
    plan(&card, "p-current");
    card.apply(&FakeSystem::answering(Ok(Staged::Current("v0.5.2 already runs".into()))));
    let results = card.results();
    assert_eq!((results.results[0].status, results.results[0].message.as_deref()), (Status::Done, Some("v0.5.2 already runs")));
    // Its folder missing: rejected.
    card.plan("p-missing", vec![serde_json::json!({ "op": "system", "tag": "v0.5.1", "dir": "system-v0.5.1" })]);
    card.apply(&staged());
    assert_eq!(card.results().results[0].code, Some(Code::Missing));
}

#[test]
fn a_plan_for_a_newer_system_or_an_unreadable_one() {
    let card = Card::new("newer");
    let inbox = card.inbox();
    fs::write(inbox.join(PLAN), br#"{"schema": 4, "id": "p-4", "changes": [{"op": "install", "file": "x.gzl"}]}"#).unwrap();
    fs::write(inbox.join("x.gzl"), "x").unwrap();
    let applied = card.apply(&staged());
    assert_eq!(applied.newer, Some(4));
    assert_eq!(card.entries(), [PLAN, "x.gzl"], "left for a newer Gizlet OS");
    assert!(matches!(state(&card.prefix()).pending, Pending::Newer { schema: 4, .. }));
    fs::write(inbox.join(PLAN), b"{\"schema\": 1, \"id\": \"p-1\", \"changes\": [").unwrap();
    card.apply(&staged());
    assert!(card.entries().is_empty(), "an unreadable plan goes with its files");
}

#[test]
fn a_change_holds_its_program_until_the_apply_at_this_boot_has_tried_it() {
    let card = Card::new("holds");
    fs::write(card.dir.join("live.gzl"), card.app(LIVE, "0.9.0")).unwrap();
    card.library.install(&card.dir.join("live.gzl")).unwrap();
    let update = card.stage("live-0.9.1.gzl", LIVE, "0.9.1", "app", &card.app(LIVE, "0.9.1"));
    card.plan("p-holds", vec![serde_json::json!({ "op": "uninstall", "id": HELLO, "kind": "app" }), update]);
    // Boot: the Launcher starts before the apply, which then runs beside it.
    assert!(holds(&card.prefix(), LIVE), "the apply at this boot has yet to start");
    assert!(!holds(&card.prefix(), SYNC), "a program the plan leaves alone");
    {
        let _apply = lock(&card.prefix()).unwrap();
        assert!(holds(&card.prefix(), LIVE), "an apply runs");
    }
    // Started all the same: its update waits for another boot, and this one holds it no longer.
    {
        let _running = card.library.open_for_run(LIVE).unwrap();
        assert_eq!(card.apply(&staged()).deferred, 1);
    }
    assert!(!holds(&card.prefix(), LIVE), "this boot's apply has ended");
    let mut mid_apply = state(&card.prefix());
    mid_apply.applying = true;
    assert!(mid_apply.holds(LIVE), "an apply that has yet to get to the change put off before");
    mid_apply.results.as_mut().unwrap().results[1].status = Status::Done;
    assert!(!mid_apply.holds(LIVE), "made, while the apply goes on with other changes");
    // The next boot: held until its apply has made the change.
    fs::remove_file(runtime_dir(&card.prefix()).join("applied")).unwrap();
    assert!(holds(&card.prefix(), LIVE));
    let applied = card.apply(&staged());
    assert_eq!((applied.done, applied.finished), (1, true));
    assert!(!holds(&card.prefix(), LIVE));
    assert_eq!(card.library.get(LIVE).unwrap().manifest.version, "0.9.1");
}

#[test]
fn progress_counts_the_finished_changes_while_applying() {
    let card = Card::new("progress");
    let a = card.stage("a.gzl", "io.gizlet.a", "1.0.0", "app", &card.app("io.gizlet.a", "1.0.0"));
    card.plan("p-progress", vec![a, serde_json::json!({ "op": "uninstall", "id": HELLO, "kind": "app" })]);
    let _apply = lock(&card.prefix()).unwrap();
    let mut state = state(&card.prefix());
    assert!(state.applying, "the lock says an apply runs");
    assert_eq!(state.progress(), Some((0, 2)));
    state.results = Some(Results { schema: 1, plan: "p-progress".into(), from: String::new(), started: String::new(), finished: None,
        results: vec![Outcome { op: "install".into(), id: Some("io.gizlet.a".into()), asset: None, version: None, tag: None, status: Status::Done, code: None, message: None, at: String::new() }] });
    assert_eq!(state.progress(), Some((1, 2)));
    state.applying = false;
    assert_eq!(state.progress(), None);
}

#[test]
fn applying_system_tracks_unfinished_system_update_in_active_plan() {
    let card = Card::new("applying-system");
    let a = card.stage("a.gzl", "io.gizlet.a", "1.0.0", "app", &card.app("io.gizlet.a", "1.0.0"));
    card.plan("p-sys", vec![
        serde_json::json!({ "op": "system", "tag": "v0.26.0", "dir": "system-v0.26.0" }),
        a,
    ]);
    let _apply = lock(&card.prefix()).unwrap();
    let mut s = state(&card.prefix());
    assert_eq!(s.applying_system(), Some("v0.26.0"));
    s.results = Some(Results {
        schema: 1,
        plan: "p-sys".into(),
        from: String::new(),
        started: String::new(),
        finished: None,
        results: vec![Outcome {
            op: "system".into(),
            id: None,
            asset: None,
            version: None,
            tag: Some("v0.26.0".into()),
            status: Status::Done,
            code: None,
            message: None,
            at: String::new(),
        }],
    });
    assert_eq!(s.applying_system(), None, "finished system update stops showing busy while remaining apps apply");
    s.results.as_mut().unwrap().results[0].status = Status::Deferred;
    assert_eq!(s.applying_system(), Some("v0.26.0"), "deferred system update is still being retried while applying");
    s.applying = false;
    assert_eq!(s.applying_system(), None);
}

#[test]
fn info_json_says_what_the_handheld_is() {
    let card = Card::new("info");
    write_info(&card.prefix()).unwrap();
    let info: Value = serde_json::from_slice(&fs::read(info_path(&card.prefix())).unwrap()).unwrap();
    let keys: Vec<&str> = info.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(keys.len(), 11);
    assert_eq!(info["unprivileged"], true, "apps and services run without root");
    for key in ["schema", "updated", "model", "targets", "tier", "base", "launcher", "runtime", "system_channel", "inbox", "unprivileged"] {
        assert!(info.get(key).is_some(), "{key}");
    }
    assert_eq!((info["schema"].as_u64(), info["inbox"].as_u64(), info["system_channel"].as_str()), (Some(1), Some(SCHEMA), Some("stable")));
    assert_eq!(info["targets"][0], apps::device_target());
    assert_eq!(info["tier"], "lite");
    assert!(info["updated"].as_str().unwrap().ends_with('Z'));
    // Installing and uninstalling write it again.
    fs::remove_file(info_path(&card.prefix())).unwrap();
    fs::write(card.dir.join("a.gzl"), card.app("io.gizlet.a", "1.0.0")).unwrap();
    Store::new(&card.library).install_file(&card.library, &card.dir.join("a.gzl")).unwrap();
    assert!(info_path(&card.prefix()).is_file());
    fs::remove_file(info_path(&card.prefix())).unwrap();
    Store::new(&card.library).uninstall(&card.library, "io.gizlet.a").unwrap();
    assert!(info_path(&card.prefix()).is_file());
}

#[test]
fn times_are_utc_rfc3339() {
    assert_eq!(rfc3339(0), "1970-01-01T00:00:00Z");
    assert_eq!(rfc3339(1_796_636_462), "2026-12-07T09:41:02Z");
    assert_eq!(rfc3339(951_868_799), "2000-02-29T23:59:59Z");
}

#[test]
fn outcomes_read_as_lines() {
    let outcome = Outcome { op: "system".into(), id: None, asset: None, version: None, tag: Some("v0.5.1".into()), status: Status::Rejected,
        code: Some(Code::Signature), message: Some("bundle signature does not verify".into()), at: String::new() };
    assert_eq!(outcome.line(), "system v0.5.1: rejected (signature): bundle signature does not verify");
    let written = serde_json::to_value(&outcome).unwrap();
    assert_eq!(written["code"], "signature");
    assert_eq!(written["status"], "rejected");
    let unstarred: Outcome = serde_json::from_str(r#"{"op": "install", "id": "io.gizlet.live", "status": "done", "code": "star", "at": ""}"#).unwrap();
    assert_eq!((unstarred.status, unstarred.code, Code::Star.word()), (Status::Done, Some(Code::Star), "star"));
}

/// The stamp `Store` records as `before`: the installed manifest's mtime, to the nanosecond.
fn stamp(card: &Card, id: &str) -> String {
    let since = fs::metadata(card.library.apps_dir().join(id).join(apps::MANIFEST)).unwrap().modified().unwrap()
        .duration_since(SystemTime::UNIX_EPOCH).unwrap();
    format!("{}.{:09}", since.as_secs(), since.subsec_nanos())
}

/// What a computer's direct install of `version` writes to `device/store/pending.json` before it replaces `id`.
fn pending(card: &Card, id: &str, version: &str, before: &str) {
    let pending = serde_json::json!({ "id": id, "before": before, "origin": { "repo": REPO, "category": null, "repository_id": 5,
        "version": version, "tag": format!("v{version}"), "sha256": "a".repeat(64), "channel": "stable" } });
    fs::write(card.prefix().join("device/store/pending.json"), pending.to_string()).unwrap();
}

#[test]
fn a_direct_install_cut_short_is_settled_at_the_next_apply() {
    let card = Card::new("cut-install");
    let store = Store::new(&card.library);
    let old = card.app(LIVE, "0.9.0");
    fs::write(card.dir.join("old.gzl"), &old).unwrap();
    let sum = crate::store::sha256_hex(&old);
    store.install_local(&card.library, &card.dir.join("old.gzl"), LIVE, Kind::App,
        Some(LocalSource { repo: REPO, repository_id: 5, version: "0.9.0", sha256: &sum, channel: Channel::Stable })).unwrap();
    let apps_dir = card.library.apps_dir();
    // Cut after the installed version was moved aside, before the new one took its place.
    let before = stamp(&card, LIVE);
    pending(&card, LIVE, "0.9.1", &before);
    fs::rename(apps_dir.join(LIVE), apps_dir.join(format!(".old-{LIVE}"))).unwrap();
    fs::create_dir_all(apps_dir.join(".install-gizlet-card/bin")).unwrap();
    fs::write(apps_dir.join(".install-gizlet-card/bin/half"), "cut").unwrap();
    card.apply(&staged());
    assert_eq!(card.library.load(&apps_dir.join(LIVE)).unwrap().manifest.version, "0.9.0", "the old version is back");
    assert_eq!(stamp(&card, LIVE), before);
    assert_eq!(store.origins()[LIVE].version, "0.9.0", "with its origin");
    assert!(!card.prefix().join("device/store/pending.json").exists());
    let leftovers: Vec<String> = fs::read_dir(&apps_dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(".old-") || name.starts_with(".install-")).collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");

    // Cut after the new version took its place, before its origin was recorded: it is recorded now.
    let before = stamp(&card, LIVE);
    pending(&card, LIVE, "0.9.1", &before);
    fs::rename(apps_dir.join(LIVE), apps_dir.join(format!(".old-{LIVE}"))).unwrap();
    let new = card.dir.join("new.gzl");
    fs::write(&new, card.app(LIVE, "0.9.1")).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    apps::unpack(&new, &apps_dir.join(LIVE)).unwrap();
    card.apply(&staged());
    assert_eq!(card.library.load(&apps_dir.join(LIVE)).unwrap().manifest.version, "0.9.1");
    let origin = store.origins()[LIVE].clone();
    assert_eq!((origin.version.as_str(), origin.tag.as_str(), origin.repository_id), ("0.9.1", "v0.9.1", Some(5)));
    assert!(!apps_dir.join(format!(".old-{LIVE}")).exists());
    assert!(!card.prefix().join("device/store/pending.json").exists());
}

/// Another `gizlet` command holds the library lock as the boot's apply starts: the apply leaves
/// the apps' folders to it, and the Store's recovery waits for it, so `pending.json` is still
/// settled at that boot, once the folders are.
#[test]
fn a_direct_install_cut_short_is_settled_while_another_command_holds_the_library() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let card = Card::new("cut-install-locked");
    let store = Store::new(&card.library);
    let old = card.app(LIVE, "0.9.0");
    fs::write(card.dir.join("old.gzl"), &old).unwrap();
    let sum = crate::store::sha256_hex(&old);
    store.install_local(&card.library, &card.dir.join("old.gzl"), LIVE, Kind::App,
        Some(LocalSource { repo: REPO, repository_id: 5, version: "0.9.0", sha256: &sum, channel: Channel::Stable })).unwrap();
    let apps_dir = card.library.apps_dir();
    // Cut after the new version took its place, before its origin was recorded.
    let journal = card.prefix().join("device/store/pending.json");
    pending(&card, LIVE, "0.9.1", &stamp(&card, LIVE));
    fs::rename(apps_dir.join(LIVE), apps_dir.join(format!(".old-{LIVE}"))).unwrap();
    let new = card.dir.join("new.gzl");
    fs::write(&new, card.app(LIVE, "0.9.1")).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    apps::unpack(&new, &apps_dir.join(LIVE)).unwrap();

    let held = card.library.lock_waiting().unwrap();
    let released = Arc::new(AtomicBool::new(false));
    let other = std::thread::spawn({
        let (released, journal) = (Arc::clone(&released), journal.clone());
        move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            let settled_while_held = !journal.exists();
            released.store(true, Ordering::SeqCst);
            drop(held);
            settled_while_held
        }
    });
    card.apply(&staged());
    assert!(released.load(Ordering::SeqCst), "the apply waits for the other command");
    assert!(!other.join().unwrap(), "pending.json is settled only after the apps' folders");
    assert_eq!(card.library.load(&apps_dir.join(LIVE)).unwrap().manifest.version, "0.9.1");
    let origin = store.origins()[LIVE].clone();
    assert_eq!((origin.version.as_str(), origin.tag.as_str(), origin.repository_id), ("0.9.1", "v0.9.1", Some(5)));
    assert!(!apps_dir.join(format!(".old-{LIVE}")).exists());
    assert!(!journal.exists());
}

#[test]
fn the_boot_discards_legacy_stars_files_left_for_the_device_or_profile() {
    let card = Card::new("device-stars");
    let device = device_stars_path(&card.prefix());
    fs::write(&device, format!("{LIVE}\n../bad\n{SYNC}\n{LIVE}\n")).unwrap();
    fs::write(device.with_file_name(format!("{STARS}.taken-0-0")), format!("{HELLO}\n")).unwrap();
    fs::write(stars_path(&card.profile()), format!("{SYNC}\n")).unwrap();
    fs::write(stars_path(&card.profile()).with_file_name(format!("{STARS}.taken-1-1")), format!("{HELLO}\n")).unwrap();
    card.apply(&staged());
    assert!(!card.stars_file());
    for dir in [card.prefix().join("device"), card.profile().join("launcher")] {
        let left: Vec<String> = fs::read_dir(&dir).unwrap().flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned()).filter(|name| name.starts_with(STARS)).collect();
        assert!(left.is_empty(), "{}: {left:?}", dir.display());
    }
}

fn make_zip_sums(files: &[(&str, &[u8], u32)]) -> Vec<u8> {
    let mut all = files.to_vec();
    let sums: String = all.iter().map(|(n, d, _)| format!("{}  {n}\n", crate::store::sha256_hex(d))).collect();
    all.push(("CHECKSUMS", sums.as_bytes(), 0o100644));
    crate::testing::zip(&all)
}

fn make_inbox_gzla(id: &str, name: &str, mount: &str, data: &[(&str, &[u8], u32)]) -> Vec<u8> {
    let meta = serde_json::json!({ "schema": 1, "id": id, "name": name, "mount": mount }).to_string().into_bytes();
    let mut files: Vec<(&str, &[u8], u32)> = vec![("asset.json", &meta, 0o100644)];
    files.extend_from_slice(data);
    make_zip_sums(&files)
}

fn make_inbox_split_gzl(id: &str, version: &str, kind: &str, assets: &[(&str, &str, &[u8])]) -> Vec<u8> {
    let mut m = serde_json::json!({
        "schema": 4, "kind": kind, "id": id, "name": "Split Inbox",
        "version": version, "runtime": 1, "target": apps::device_target(), "tier": "lite",
        "entry": "bin/hello",
        "assets": assets.iter().map(|(n, mnt, b)| serde_json::json!({
            "name": n, "mount": mnt, "size": b.len(), "sha256": crate::store::sha256_hex(b)
        })).collect::<Vec<_>>()
    });
    if kind == "service" {
        m["settings"] = "bin/hello".into();
    }
    let mb = m.to_string().into_bytes();
    make_zip_sums(&[("manifest.json", &mb, 0o100644), ("bin/hello", b"#!/bin/sh\necho hi\n", 0o100755)])
}

#[test]
fn inbox_schema2_parses_and_applies_split_assets_with_file_and_reuse() {
    let card = Card::new("schema2-split");
    let sha_a = "a".repeat(64);
    let sha_b = "b".repeat(64);

    // Schema 1 plan rejects install assets; schema 2 accepts file and reuse entries.
    let s1_with_assets = serde_json::json!({
        "schema": 1, "id": "p-s1", "changes": [{
            "op": "install", "file": "a.gzl", "id": LIVE, "version": "1.0.0", "kind": "app",
            "size": 10, "sha256": sha_a,
            "assets": [{ "name": "common", "file": "a-assets-common.gzla", "mount": "assets", "size": 20, "sha256": sha_b }]
        }]
    });
    let Pending::Plan(p1) = parse_plan(&serde_json::to_vec(&s1_with_assets).unwrap()) else { panic!() };
    assert!(matches!(&p1.changes[0], Change::Invalid { message, .. } if message.contains("schema 2")));

    let s2_plan = serde_json::json!({
        "schema": 2, "id": "p-s2-parse", "changes": [{
            "op": "install", "file": "a.gzl", "id": LIVE, "version": "1.0.0", "kind": "app",
            "size": 10, "sha256": sha_a,
            "assets": [
                { "name": "common", "file": "a-assets-common.gzla", "mount": "assets", "size": 20, "sha256": sha_b },
                { "name": "hd", "mount": "assets/hd", "size": 30, "sha256": sha_b, "reuse": true }
            ]
        }]
    });
    let Pending::Plan(p2) = parse_plan(&serde_json::to_vec(&s2_plan).unwrap()) else { panic!() };
    assert_eq!(p2.changes[0].entries(), ["a.gzl", "a-assets-common.gzla"]);

    // 1. Fresh install of Schema 4 app & Schema 4 service via plan schema 2 with staged `.gzla` files.
    let app_gzla = make_inbox_gzla(LIVE, "common", "assets", &[("data.pak", b"PAK-CONTENT", 0o100644)]);
    let app_v1 = make_inbox_split_gzl(LIVE, "1.0.0", "app", &[("common", "assets", &app_gzla)]);
    let svc_gzla = make_inbox_gzla(SYNC, "models", "models", &[("m.bin", b"MODEL", 0o100644)]);
    let svc_v1 = make_inbox_split_gzl(SYNC, "1.0.0", "service", &[("models", "models", &svc_gzla)]);

    fs::write(card.inbox().join("live-1.0.0.gzl"), &app_v1).unwrap();
    fs::write(card.inbox().join("io.gizlet.live-assets-common.gzla"), &app_gzla).unwrap();
    fs::write(card.inbox().join("sync-1.0.0.gzl"), &svc_v1).unwrap();
    fs::write(card.inbox().join("io.gizlet.sync-assets-models.gzla"), &svc_gzla).unwrap();
    fs::write(card.inbox().join("stray.gzla"), b"junk").unwrap();

    let plan = serde_json::json!({
        "schema": 2, "id": "p-split-1", "from": "Gizlet for macOS 0.5.0",
        "changes": [
            {
                "op": "install", "file": "live-1.0.0.gzl", "id": LIVE, "version": "1.0.0", "kind": "app",
                "size": app_v1.len(), "sha256": crate::store::sha256_hex(&app_v1),
                "repo": REPO, "repository_id": 42, "channel": "stable",
                "assets": [{
                    "name": "common", "file": "io.gizlet.live-assets-common.gzla", "mount": "assets",
                    "size": app_gzla.len(), "sha256": crate::store::sha256_hex(&app_gzla)
                }]
            },
            {
                "op": "install", "file": "sync-1.0.0.gzl", "id": SYNC, "version": "1.0.0", "kind": "service",
                "size": svc_v1.len(), "sha256": crate::store::sha256_hex(&svc_v1),
                "assets": [{
                    "name": "models", "file": "io.gizlet.sync-assets-models.gzla", "mount": "models",
                    "size": svc_gzla.len(), "sha256": crate::store::sha256_hex(&svc_gzla)
                }]
            }
        ]
    });
    fs::write(card.inbox().join(PLAN), serde_json::to_vec_pretty(&plan).unwrap()).unwrap();
    let applied = card.apply(&staged());
    assert_eq!((applied.done, applied.rejected, applied.deferred, applied.finished), (2, 0, 0, true));
    assert_eq!(card.entries(), [RESULTS], "all .gzl, .gzla and strays cleaned");
    assert_eq!(fs::read(card.library.apps_dir().join(LIVE).join("assets/data.pak")).unwrap(), b"PAK-CONTENT");
    assert_eq!(fs::read(card.library.services_dir().join(SYNC).join("models/m.bin")).unwrap(), b"MODEL");
    let origin = Store::new(&card.library).origin(LIVE).unwrap();
    assert_eq!(origin.assets.as_ref().unwrap().len(), 1);
    assert_eq!(origin.assets.as_ref().unwrap()[0].name, "common");

    #[cfg(unix)]
    let orig_ino = {
        use std::os::unix::fs::MetadataExt;
        fs::metadata(card.library.apps_dir().join(LIVE).join("assets/data.pak")).unwrap().ino()
    };

    // 2. Code-only update via plan schema 2 with `reuse: true` (no .gzla in inbox):
    //    deferred while running, then succeeds with hard-link reuse!
    let app_v2 = make_inbox_split_gzl(LIVE, "1.1.0", "app", &[("common", "assets", &app_gzla)]);
    fs::write(card.inbox().join("live-1.1.0.gzl"), &app_v2).unwrap();
    let plan2 = serde_json::json!({
        "schema": 2, "id": "p-split-2", "from": "Gizlet for macOS 0.5.0",
        "changes": [{
            "op": "install", "file": "live-1.1.0.gzl", "id": LIVE, "version": "1.1.0", "kind": "app",
            "size": app_v2.len(), "sha256": crate::store::sha256_hex(&app_v2),
            "repo": REPO, "repository_id": 42, "channel": "stable",
            "assets": [{
                "name": "common", "mount": "assets",
                "size": app_gzla.len(), "sha256": crate::store::sha256_hex(&app_gzla),
                "reuse": true
            }]
        }]
    });
    fs::write(card.inbox().join(PLAN), serde_json::to_vec_pretty(&plan2).unwrap()).unwrap();
    {
        let _running = card.library.open_for_run(LIVE).unwrap();
        let deferred = card.apply(&staged());
        assert_eq!((deferred.done, deferred.deferred, deferred.finished), (0, 1, false));
        assert_eq!(card.entries(), ["live-1.1.0.gzl", PLAN, RESULTS]);
    }
    let applied2 = card.apply(&staged());
    assert_eq!((applied2.done, applied2.rejected, applied2.deferred, applied2.finished), (1, 0, 0, true));
    assert_eq!(card.library.get(LIVE).unwrap().manifest.version, "1.1.0");
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let new_ino = fs::metadata(card.library.apps_dir().join(LIVE).join("assets/data.pak")).unwrap().ino();
        assert_eq!(new_ino, orig_ino, "inbox reuse: true must hard-link unchanged asset");
    }

    // 3. `reuse: true` without `.gzla` when installed asset is tampered rejects clearly with Code::Checksum.
    fs::write(card.library.apps_dir().join(LIVE).join("assets/data.pak"), b"TAMPERED").unwrap();
    let app_v3 = make_inbox_split_gzl(LIVE, "1.2.0", "app", &[("common", "assets", &app_gzla)]);
    fs::write(card.inbox().join("live-1.2.0.gzl"), &app_v3).unwrap();
    let plan3 = serde_json::json!({
        "schema": 2, "id": "p-split-3", "from": "Gizlet for macOS 0.5.0",
        "changes": [{
            "op": "install", "file": "live-1.2.0.gzl", "id": LIVE, "version": "1.2.0", "kind": "app",
            "size": app_v3.len(), "sha256": crate::store::sha256_hex(&app_v3),
            "assets": [{
                "name": "common", "mount": "assets",
                "size": app_gzla.len(), "sha256": crate::store::sha256_hex(&app_gzla),
                "reuse": true
            }]
        }]
    });
    fs::write(card.inbox().join(PLAN), serde_json::to_vec_pretty(&plan3).unwrap()).unwrap();
    let applied3 = card.apply(&staged());
    assert_eq!((applied3.done, applied3.rejected, applied3.finished), (0, 1, true));
    let outcome = &card.results().results[0];
    assert_eq!(outcome.code, Some(Code::Checksum));
    assert!(outcome.message.as_deref().unwrap_or("").contains("cannot be reused"));
    assert_eq!(card.library.get(LIVE).unwrap().manifest.version, "1.1.0");

    // 4. Deferred Schema 2 install with a staged `.gzla` keeps BOTH `.gzl` and `.gzla` until next apply.
    fs::write(card.inbox().join("live-1.2.0.gzl"), &app_v3).unwrap();
    fs::write(card.inbox().join("io.gizlet.live-assets-common.gzla"), &app_gzla).unwrap();
    let plan4 = serde_json::json!({
        "schema": 2, "id": "p-split-4", "from": "Gizlet for macOS 0.5.0",
        "changes": [{
            "op": "install", "file": "live-1.2.0.gzl", "id": LIVE, "version": "1.2.0", "kind": "app",
            "size": app_v3.len(), "sha256": crate::store::sha256_hex(&app_v3),
            "assets": [{
                "name": "common", "file": "io.gizlet.live-assets-common.gzla", "mount": "assets",
                "size": app_gzla.len(), "sha256": crate::store::sha256_hex(&app_gzla)
            }]
        }]
    });
    fs::write(card.inbox().join(PLAN), serde_json::to_vec_pretty(&plan4).unwrap()).unwrap();
    {
        let _running = card.library.open_for_run(LIVE).unwrap();
        let deferred = card.apply(&staged());
        assert_eq!((deferred.done, deferred.deferred, deferred.finished), (0, 1, false));
        assert_eq!(card.entries(), ["io.gizlet.live-assets-common.gzla", "live-1.2.0.gzl", PLAN, RESULTS]);
    }
    let applied4 = card.apply(&staged());
    assert_eq!((applied4.done, applied4.rejected, applied4.deferred, applied4.finished), (1, 0, 0, true));
    assert_eq!(card.library.get(LIVE).unwrap().manifest.version, "1.2.0");
    assert_eq!(fs::read(card.library.apps_dir().join(LIVE).join("assets/data.pak")).unwrap(), b"PAK-CONTENT");
    assert_eq!(card.entries(), [RESULTS]);
}

#[test]
fn inbox_v3_asset_add_flat_and_nested_and_asset_remove() {
    let card = Card::new("schema3-dlc");
    let base_gzla = make_inbox_gzla(LIVE, "base", "data", &[("core.pak", b"CORE", 0o100644)]);
    let voice_gzla = make_inbox_gzla(LIVE, "zh-audio", "audio/zh", &[("intro.ogg", b"VOICE", 0o100644)]);
    let hd_gzla = make_inbox_gzla(LIVE, "hd-pack", "hd", &[("tex.bin", b"HDTEX", 0o100644)]);

    // Schema 5 package with required hosted `base`, optional hosted `zh-audio` & `hd-pack`, and local-only `rom`.
    let m5 = serde_json::json!({
        "schema": 5, "kind": "app", "id": LIVE, "name": "Schema 5 Inbox",
        "version": "1.0.0", "runtime": 1, "target": apps::device_target(), "tier": "lite",
        "entry": "bin/hello",
        "assets": [
            {
                "name": "base", "mount": "data", "download": true, "required": true,
                "size": base_gzla.len(), "sha256": crate::store::sha256_hex(&base_gzla)
            },
            {
                "name": "zh-audio", "mount": "audio/zh", "download": true, "required": false,
                "title": "Chinese Audio",
                "size": voice_gzla.len(), "sha256": crate::store::sha256_hex(&voice_gzla)
            },
            {
                "name": "hd-pack", "mount": "hd", "download": true, "required": false,
                "title": "HD Textures",
                "size": hd_gzla.len(), "sha256": crate::store::sha256_hex(&hd_gzla)
            },
            {
                "name": "rom", "kind": "file", "mount": "game.gba", "download": false, "required": false
            }
        ]
    });
    let m5_bytes = m5.to_string().into_bytes();
    let app_gzl = make_zip_sums(&[("manifest.json", &m5_bytes, 0o100644), ("bin/hello", b"#!/bin/sh\necho hi\n", 0o100755)]);

    // Schema 2 plan must reject `asset_add` and `asset_remove`.
    let s2_reject = serde_json::json!({
        "schema": 2, "id": "p-s2-rej", "changes": [
            {
                "op": "asset_add", "id": LIVE, "name": "zh-audio", "mount": "audio/zh",
                "size": voice_gzla.len(), "sha256": crate::store::sha256_hex(&voice_gzla),
                "file": "zh.gzla"
            },
            { "op": "asset_remove", "id": LIVE, "name": "zh-audio" }
        ]
    });
    let Pending::Plan(p2) = parse_plan(&serde_json::to_vec(&s2_reject).unwrap()) else { panic!() };
    assert!(matches!(&p2.changes[0], Change::Invalid { message, .. } if message.contains("schema 3")));
    assert!(matches!(&p2.changes[1], Change::Invalid { message, .. } if message.contains("schema 3")));

    // 1. Install Schema 5 base app (with only required `base` asset; optional & local omitted).
    fs::write(card.inbox().join("live-1.0.0.gzl"), &app_gzl).unwrap();
    fs::write(card.inbox().join("base.gzla"), &base_gzla).unwrap();
    let p_install = serde_json::json!({
        "schema": 3, "id": "p-v3-install", "from": "card-tool 0.6.0",
        "changes": [{
            "op": "install", "file": "live-1.0.0.gzl", "id": LIVE, "version": "1.0.0", "kind": "app",
            "size": app_gzl.len(), "sha256": crate::store::sha256_hex(&app_gzl),
            "repo": REPO, "repository_id": 77, "channel": "stable",
            "assets": [{
                "name": "base", "mount": "data", "file": "base.gzla",
                "size": base_gzla.len(), "sha256": crate::store::sha256_hex(&base_gzla)
            }]
        }]
    });
    fs::write(card.inbox().join(PLAN), serde_json::to_vec_pretty(&p_install).unwrap()).unwrap();
    let res1 = card.apply(&staged());
    assert_eq!((res1.done, res1.rejected, res1.finished), (1, 0, true));
    let app_dir = card.library.apps_dir().join(LIVE);
    assert_eq!(fs::read(app_dir.join("data/core.pak")).unwrap(), b"CORE");
    assert!(!app_dir.join("audio/zh/intro.ogg").exists());
    // Write a profile save to ensure DLC add/remove preserves saves.
    let save_dir = card.library.saves(LIVE);
    fs::create_dir_all(&save_dir).unwrap();
    fs::write(save_dir.join("slot0.sav"), b"MY-SAVE").unwrap();

    // 2. Plan schema 3: flat `asset_add` + nested `"asset": {...}` `asset_add` (using `action` alias),
    //    deferred once while app is running (keeping BOTH `.gzla` files in inbox), then applied cleanly!
    fs::write(card.inbox().join("zh.gzla"), &voice_gzla).unwrap();
    fs::write(card.inbox().join("hd.gzla"), &hd_gzla).unwrap();
    let p_add = serde_json::json!({
        "schema": 3, "id": "p-v3-add", "from": "card-tool 0.6.0",
        "changes": [
            {
                "op": "asset_add", "id": LIVE, "name": "zh-audio", "mount": "audio/zh",
                "size": voice_gzla.len(), "sha256": crate::store::sha256_hex(&voice_gzla),
                "file": "zh.gzla"
            },
            {
                "action": "asset_add", "id": LIVE,
                "asset": {
                    "name": "hd-pack", "mount": "hd",
                    "size": hd_gzla.len(), "sha256": crate::store::sha256_hex(&hd_gzla),
                    "file": "hd.gzla"
                }
            }
        ]
    });
    fs::write(card.inbox().join(PLAN), serde_json::to_vec_pretty(&p_add).unwrap()).unwrap();
    {
        let _running = card.library.open_for_run(LIVE).unwrap();
        let deferred = card.apply(&staged());
        assert_eq!((deferred.done, deferred.deferred, deferred.finished), (0, 2, false));
        assert_eq!(card.entries(), ["hd.gzla", PLAN, RESULTS, "zh.gzla"]);
    }
    let res2 = card.apply(&staged());
    assert_eq!((res2.done, res2.rejected, res2.deferred, res2.finished), (2, 0, 0, true));
    assert_eq!(fs::read(app_dir.join("audio/zh/intro.ogg")).unwrap(), b"VOICE");
    assert_eq!(fs::read(app_dir.join("hd/tex.bin")).unwrap(), b"HDTEX");
    assert!(app_dir.join(".gizlet/assets/zh-audio.CHECKSUMS").is_file());
    assert!(app_dir.join(".gizlet/assets/hd-pack.CHECKSUMS").is_file());
    assert_eq!(card.entries(), [RESULTS]);
    let results2 = card.results();
    assert_eq!(results2.results[0].asset.as_deref(), Some("zh-audio"));
    assert_eq!(results2.results[1].asset.as_deref(), Some("hd-pack"));

    // 3. Plan schema 3: `asset_remove` removes optional `zh-audio` (pruning `audio/zh` & `audio`),
    //    and rejects removing required `base`.
    let p_rm = serde_json::json!({
        "schema": 3, "id": "p-v3-rm", "from": "card-tool 0.6.0",
        "changes": [
            { "op": "asset_remove", "id": LIVE, "name": "zh-audio" },
            { "op": "asset_remove", "id": LIVE, "name": "base" }
        ]
    });
    fs::write(card.inbox().join(PLAN), serde_json::to_vec_pretty(&p_rm).unwrap()).unwrap();
    let res3 = card.apply(&staged());
    assert_eq!((res3.done, res3.rejected, res3.finished), (1, 1, true));
    assert!(!app_dir.join("audio").exists(), "empty parent dirs pruned after DLC removal");
    assert!(!app_dir.join(".gizlet/assets/zh-audio.CHECKSUMS").exists());
    assert_eq!(fs::read(app_dir.join("data/core.pak")).unwrap(), b"CORE");
    assert_eq!(fs::read(app_dir.join("hd/tex.bin")).unwrap(), b"HDTEX");
    assert_eq!(fs::read(save_dir.join("slot0.sav")).unwrap(), b"MY-SAVE");
    assert_eq!(card.results().results[1].code, Some(Code::Invalid));
}

#[test]
fn pending_item_rgb_handles_non_ascii_colors_without_panicking() {
    let make = |color: Option<&str>| PendingItem {
        id: "dev.example.demo".into(),
        kind: Kind::App,
        name: "Demo".into(),
        names: BTreeMap::new(),
        version: "1.0.0".into(),
        color: color.map(str::to_string),
        platform: None,
        category: None,
        tags: vec![],
        requires_local_assets: false,
        icon_path: None,
    };
    assert_eq!(make(Some("#1fb8a6")).rgb(), Some([0x1f, 0xb8, 0xa6]));
    assert_eq!(make(Some("#€abc")).rgb(), None);
    assert_eq!(make(Some("#zzzzzz")).rgb(), None);
    assert_eq!(make(Some("#123")).rgb(), None);
    assert_eq!(make(None).rgb(), None);
}

#[cfg(unix)]
#[test]
fn inbox_preview_skips_non_regular_files_such_as_fifos_without_blocking() {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let card = Card::new("fifo-preview");
    fs::create_dir_all(card.inbox()).unwrap();
    let fifo = card.inbox().join("blocked.gzl");
    let cpath = CString::new(fifo.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(cpath.as_ptr(), 0o600) }, 0);

    let plan = serde_json::json!({
        "schema": 1,
        "id": "p-fifo",
        "from": "card-tool 0.6.0",
        "changes": [
            {
                "op": "install",
                "repo": "github.com/example/fifo",
                "id": "dev.example.fifo",
                "kind": "app",
                "version": "1.0.0",
                "file": "blocked.gzl"
            }
        ]
    });
    fs::write(card.inbox().join(PLAN), serde_json::to_vec_pretty(&plan).unwrap()).unwrap();

    // Must complete promptly without blocking on `File::open` of the FIFO, and reject it.
    let res = card.apply(&staged());
    assert_eq!((res.done, res.rejected, res.finished), (0, 1, true));
    assert_eq!(card.results().results[0].code, Some(Code::Invalid));
    // LiveTracker drop cleans up both `progress.json` and extracted preview `icons/`.
    assert!(!runtime_dir(&card.prefix()).join(PROGRESS).exists());
    assert!(!runtime_dir(&card.prefix()).join("icons").exists());
}
