use super::*;
use std::os::unix::fs::symlink;
use std::path::PathBuf;

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn temp(name: &str) -> Temp {
    let path = std::env::temp_dir().join(format!("gizlet-download-{name}-{}", std::process::id()));
    fs::create_dir(&path).unwrap();
    Temp(path)
}
const APP: &str = "test.reader";
const A: &str = "0123456789abcdef";
const B: &str = "1234567890abcdef";
fn actor(profile: &str) -> Actor {
    Actor {
        app: Some(APP.into()),
        profile: Some(profile.into()),
    }
}
fn manifest(scope: &str) -> Value {
    json!({"kind":"file","scope":scope,"dest":"library/file", "size":3, "sha256":crate::store::sha256_hex(b"abc"),
           "url":"https://example.org/test","dedup_key":"f"})
}
#[test]
fn jobs_are_durable_private_and_deduplicated_by_target() {
    let root = temp("queue");
    let mut q = Queue::load(&root.0).unwrap();
    let shared = q.submit(&actor(A), manifest("shared")).unwrap();
    assert_eq!(shared, q.submit(&actor(B), manifest("shared")).unwrap());
    let a = q.submit(&actor(A), manifest("save")).unwrap();
    let b = q.submit(&actor(B), manifest("save")).unwrap();
    assert_ne!(a, b);
    let mut forged = manifest("shared");
    forged["app_id"] = json!("test.another");
    assert!(q.submit(&actor(A), forged).is_err());
    let mut q = Queue::load(&root.0).unwrap();
    let a = a["job_id"].as_str().unwrap();
    assert_eq!(q.snapshot().filtered(&actor(A))["waiting"].as_array().unwrap().len(), 2);
    assert!(q.snapshot().find(&actor(B), a).is_err());
    assert!(q.cancel(&actor(B), a).is_err());
    let stage = root.0.join("device/downloads/staging").join(a);
    fs::create_dir(&stage).unwrap();
    fs::write(stage.join("1.part"), b"x").unwrap();
    q.cancel(&actor(A), a).unwrap();
    assert!(!stage.exists());
    let other = Actor {
        app: Some("test.another".into()),
        profile: Some(A.into()),
    };
    assert!(q.cancel(&other, shared["job_id"].as_str().unwrap()).is_err());
    q.clear(APP).unwrap();
    assert_eq!(q.snapshot().waiting.len(), 1);
    assert_eq!(q.snapshot().waiting[0].profile_id.as_deref(), Some(B));
}
#[test]
fn migration_is_idempotent_and_keeps_both_editions() {
    let root = temp("migrate");
    let library = apps::Library::new(root.0.clone());
    library.prepare_shared(APP, None).unwrap();
    let profile = profiles::Profiles::new(root.0.clone()).current_id().unwrap();
    let path = storage::save(&root.0, &profile, APP).join("library/lingo");
    fs::create_dir_all(&path).unwrap();
    fs::write(path.join("one"), "first").unwrap();
    assert_eq!(storage::migrate(&library, APP, "library/lingo").unwrap(), None);
    fs::create_dir(&path).unwrap();
    fs::write(path.join("one"), "second").unwrap();
    let rel = storage::migrate(&library, APP, "library/lingo").unwrap().unwrap();
    assert_eq!(storage::migrate(&library, APP, "library/lingo").unwrap(), Some(rel.clone()));
    assert_eq!(fs::read(library.shared(APP).join(rel).join("one")).unwrap(), b"second");
    assert_eq!(fs::read(library.shared(APP).join("library/lingo/one")).unwrap(), b"first");
    assert!(storage::migrate(&library, APP, "../home").is_err());
}
#[test]
fn commit_exchanges_nonempty_directories_and_rejects_links() {
    let tmp = temp("commit");
    let target = tmp.0.join("shared");
    let holding = tmp.0.join("promoting");
    let stage = tmp.0.join("stage");
    fs::create_dir_all(target.join("library/book")).unwrap();
    fs::create_dir(&holding).unwrap();
    fs::create_dir(&stage).unwrap();
    fs::write(target.join("library/book/old"), b"old").unwrap();
    fs::write(stage.join("new"), b"new").unwrap();
    symlink(&tmp.0, target.join("out")).unwrap();
    for bad in ["../other", "out/other", "/other", "library/./other", "library\\other", "out"] {
        assert!(storage::commit(&target, &holding, &stage, Path::new(bad)).is_err());
    }
    assert!(!tmp.0.join("other").exists());
    storage::commit(&target, &holding, &stage, Path::new("library/book")).unwrap();
    assert!(!target.join("library/book/old").exists());
    assert_eq!(fs::read(target.join("library/book/new")).unwrap(), b"new");
}
#[test]
fn socket_submit_survives_disconnect_and_reaches_only_the_submitters_save() {
    let tmp = temp("socket");
    let queue = Arc::new(Mutex::new(Queue::load(&tmp.0).unwrap()));
    let save = storage::save(&tmp.0, A, APP);
    fs::create_dir_all(&save).unwrap();
    let source = tmp.0.join("fixture");
    fs::write(&source, b"abc").unwrap();
    let mut spec = manifest("save");
    spec["url"] = json!(format!("file://{}", source.display()));
    let (mut client, server) = UnixStream::pair().unwrap();
    let q = queue.clone();
    let serving = thread::spawn(move || receive(&q, server));
    client
        .write_all(&serde_json::to_vec(&Request::Submit(actor(A), spec)).unwrap())
        .unwrap();
    client.shutdown(Shutdown::Write).unwrap();
    let submitted = serde_json::from_reader::<_, Result<Value>>(client).unwrap().unwrap();
    serving.join().unwrap().unwrap();
    drop(queue);
    let reloaded = Mutex::new(Queue::load(&tmp.0).unwrap());
    queue::drain(&reloaded).unwrap();
    let job = status(&tmp.0)
        .unwrap()
        .find(&actor(A), submitted["job_id"].as_str().unwrap())
        .unwrap();
    assert_eq!(job["state"], "completed", "{job}");
    assert_eq!(fs::read(save.join("library/file")).unwrap(), b"abc");
    assert!(!storage::save(&tmp.0, B, APP).exists());
}

#[test]
fn clear_fences_active_work_across_restart_and_preserves_private_content() {
    let tmp = temp("clear");
    let lib = apps::Library::new(tmp.0.clone());
    let public = lib.prepare_shared(APP, None).unwrap();
    fs::write(public.join("public"), b"shared").unwrap();
    let save = storage::save(&tmp.0, A, APP);
    fs::create_dir_all(&save).unwrap();
    fs::write(save.join("progress"), b"private").unwrap();
    let mut q = Queue::load(&tmp.0).unwrap();
    q.submit(&actor(A), manifest("save")).unwrap();
    let mut high = manifest("shared");
    high["priority"] = json!("high");
    let reply = q.submit(&actor(A), high).unwrap();
    let id = reply["job_id"].as_str().unwrap();
    assert_eq!(q.take().unwrap().unwrap().id, id);
    q.clear(APP).unwrap();
    let before = q.snapshot().filtered(&actor(A));
    assert_eq!(before["active"]["cancelling"], true);
    let q = Queue::load(&tmp.0).unwrap();
    let after = q.snapshot().filtered(&actor(A));
    assert!(after["revision"].as_u64() > before["revision"].as_u64());
    assert_eq!(after["waiting"][0]["scope"], "save");
    assert_eq!(q.snapshot().find(&actor(A), id).unwrap()["state"], "cancelled");
    assert_eq!(fs::read(save.join("progress")).unwrap(), b"private");
    assert!(public.is_dir() && !public.join("public").exists());
}
