//! The verified app broker is the public endpoint. Only root can reach the
//! transient worker socket or read the complete device-wide queue.
mod engine;
mod power;
mod queue;
mod storage;
#[cfg(test)]
mod tests;

use crate::apps;
use gizlet_base::{users, profiles};
use queue::{Queue, Snapshot};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::fd::FromRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

pub use queue::bulk_root_for;
pub use storage::usage;
type Result<T> = std::result::Result<T, String>;
const SOCKET: &str = "/run/gizlet-downloads.sock";
const MAX_MANIFEST: u64 = 8 << 20;
fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

#[derive(Default, Serialize, Deserialize)]
struct Actor {
    app: Option<String>,
    profile: Option<String>,
}

#[derive(Serialize, Deserialize)]
enum Request {
    Submit(Actor, Value),
    Cancel(Actor, String),
    Snapshot(Actor),
    Clear(String),
    Resume,
}

fn read_json(reader: impl Read, limit: u64) -> Result<Value> {
    let mut bytes = Vec::new();
    reader.take(limit + 1).read_to_end(&mut bytes).map_err(err)?;
    if bytes.len() as u64 > limit {
        return Err("manifest too large".into());
    }
    serde_json::from_slice(&bytes).map_err(err)
}

fn status(prefix: &Path) -> Result<Snapshot> {
    match fs::read(prefix.join("device/downloads/status.json")) {
        Ok(data) => serde_json::from_slice(&data).map_err(err),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Snapshot::default()),
        Err(e) => Err(err(e)),
    }
}

// A single long-lived broker command per app, ended by the supervisor. No
// subprocess per frame, and an idle watcher never activates the worker.
fn watch(prefix: &Path, actor: &Actor) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let path = prefix.join("device/downloads/status.json");
    let mut last = None;
    let mut previous = None;
    loop {
        let stamp = fs::metadata(&path).ok().map(|m| (m.ino(), m.mtime(), m.mtime_nsec()));
        if last != Some(stamp) {
            let mut doc = status(prefix)?.filtered(actor);
            let rev = doc["revision"].take();
            if previous.as_ref() != Some(&doc) {
                previous = Some(doc.clone());
                doc["revision"] = rev;
                writeln!(io::stdout().lock(), "{doc}").map_err(err)?;
            }
            last = Some(stamp);
        }
        thread::sleep(Duration::from_millis(200));
    }
}

pub fn command(library: &apps::Library, command: &str, args: &[String]) -> Result<()> {
    let mut args: Vec<_> = args.iter().map(String::as_str).collect();
    if args.last() == Some(&"--json") {
        args.pop();
    }
    let owner = std::env::var(gizlet_base::names::FOR_ENV).ok();
    let admin = owner.is_none();
    if owner.as_ref().is_some_and(|id| !gizlet_base::names::is_valid_id(id)) {
        return Err("invalid caller".into());
    }
    let prefix = library.prefix();
    let profile = || profiles::Profiles::new(prefix.into()).current_id();
    let mut actor = Actor {
        app: owner,
        profile: if admin { None } else { Some(profile()?) },
    };
    if admin && args.contains(&"--app") {
        let index = args.iter().position(|a| *a == "--app").unwrap();
        if index + 1 >= args.len() {
            return Err("missing application ID".into());
        }
        let id = args.remove(index + 1);
        if !gizlet_base::names::is_valid_id(id) {
            return Err("invalid application".into());
        }
        args.remove(index);
        actor.app = Some(id.to_owned());
    }
    let response = match (command, args.as_slice()) {
        ("shared", ["usage"]) => json!(usage(library, actor.app.as_deref()).map_err(err)?),
        ("shared", ["usage", id]) if admin && gizlet_base::names::is_valid_id(id) => json!(usage(library, Some(id)).map_err(err)?),
        ("shared", ["clear", id, "--yes"]) if admin => clear(library, id)?,
        ("shared", ["migrate", path]) => {
            let id = actor.app.as_deref().ok_or("app required")?;
            json!({"import": storage::migrate(library, id, path)?})
        }
        ("download", ["capabilities"]) => json!({"version": if users::on_device() {1} else {0}}),
        ("download", ["worker"]) if admin => return serve(prefix),
        ("download", ["watch"]) => return watch(prefix, &actor),
        ("download", ["list", "--all"]) if admin => status(prefix)?.filtered(&actor),
        ("download", ["list"]) => status(prefix)?.filtered(&actor),
        ("download", ["status", id]) => status(prefix)?.find(&actor, id)?,
        ("download", ["cancel", id]) => request(Request::Cancel(actor, (*id).into()))?,
        ("download", ["submit", "-"]) => {
            let spec = read_json(io::stdin().lock(), MAX_MANIFEST)?;
            if admin && actor.app.is_none() {
                actor.app = std::env::var("GIZLET_APP_ID")
                    .ok()
                    .or_else(|| spec["app_id"].as_str().map(String::from));
            }
            if spec["scope"] == "save" {
                actor.profile = Some(profile()?);
            }
            request(Request::Submit(actor, spec))?
        }
        _ => return Err(format!("invalid {command} arguments, see gizlet help")),
    };
    println!("{response}");
    Ok(())
}

pub fn clear(library: &apps::Library, id: &str) -> Result<Value> {
    if !gizlet_base::names::is_valid_id(id) {
        return Err("invalid application".into());
    }
    if users::on_device() {
        request(Request::Clear(id.into()))
    } else {
        Queue::load(library.prefix())?.clear(id)
    }
}

pub fn resume(library: &apps::Library) -> Result<()> {
    let dir = library.device_dir().join("downloads/jobs");
    if !dir.try_exists().map_err(err)? {
        return Ok(());
    }
    // Inspect records as well as the snapshot: power can fail between writes.
    for entry in fs::read_dir(dir).map_err(err)? {
        let file = entry.map_err(err)?.path();
        if file.extension().is_none_or(|v| v != "json") {
            continue;
        }
        let Ok(job) = serde_json::from_slice::<Value>(&fs::read(file).map_err(err)?) else {
            continue;
        };
        if matches!(job["state"].as_str(), Some("pending" | "downloading")) {
            return request(Request::Resume).map(drop);
        }
    }
    let previous = status(library.prefix())?;
    if previous.active.is_some() || !previous.waiting.is_empty() {
        request(Request::Resume)?;
    }
    Ok(())
}

fn request(req: Request) -> Result<Value> {
    if !users::enforced() {
        return Err("requires Gizlet OS".into());
    }
    if !Path::new(SOCKET).exists() {
        let mut cmd = std::process::Command::new("/usr/bin/systemd-run");
        cmd.args([
            "--quiet",
            "--service-type=exec",
            "--unit=gizlet-download-worker",
            "--property=Nice=10",
            "--property=IOSchedulingClass=idle",
            "--property=Restart=on-failure",
            "--property=UMask=0077",
            "--socket-property=SocketMode=0600",
            "--socket-property=RemoveOnStop=yes",
            "--socket-property=ListenStream=/run/gizlet-downloads.sock",
            "--expand-environment=no",
            "/usr/bin/gizlet",
            "download",
            "worker",
        ]);
        let output = gizlet_base::process::isolate_child(&mut cmd)
            .output()
            .map_err(err)?;
        if !output.status.success() && !Path::new(SOCKET).exists() {
            return Err(String::from_utf8_lossy(&output.stderr).into());
        }
    }
    let mut stream = UnixStream::connect(SOCKET).map_err(err)?;
    let timeout = Some(Duration::from_secs(30));
    stream.set_read_timeout(timeout).map_err(err)?;
    stream.set_write_timeout(timeout).map_err(err)?;
    stream.write_all(&serde_json::to_vec(&req).map_err(err)?).map_err(err)?;
    stream.shutdown(Shutdown::Write).map_err(err)?;
    serde_json::from_reader::<_, Result<Value>>(io::BufReader::new(stream)).map_err(err)?
}

fn receive(queue: &Mutex<Queue>, mut stream: UnixStream) -> Result<()> {
    stream.set_nonblocking(false).map_err(err)?;
    let timeout = Some(Duration::from_secs(10));
    stream.set_read_timeout(timeout).map_err(err)?;
    stream.set_write_timeout(timeout).map_err(err)?;
    let request = read_json(&stream, MAX_MANIFEST + 4096).and_then(|v| serde_json::from_value(v).map_err(err));
    let result = request.and_then(|r| {
        let mut q = queue.lock().unwrap();
        match r {
            Request::Submit(actor, spec) => q.submit(&actor, spec),
            Request::Cancel(actor, id) => q.cancel(&actor, &id),
            Request::Snapshot(actor) => Ok(q.snapshot().filtered(&actor)),
            Request::Clear(id) => q.clear(&id),
            Request::Resume => Ok(Value::Null),
        }
    });
    stream.write_all(&serde_json::to_vec(&result).map_err(err)?).map_err(err)
}

fn serve(prefix: &Path) -> Result<()> {
    if !users::enforced()
        || std::env::var("LISTEN_PID").ok() != Some(std::process::id().to_string())
        || std::env::var("LISTEN_FDS").as_deref() != Ok("1")
    {
        return Err("download worker requires socket activation".into());
    }
    // systemd passes our sole listening descriptor as fd 3.
    if unsafe { libc::fcntl(3, libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
        return Err(err(io::Error::last_os_error()));
    }
    let listener = unsafe { UnixListener::from_raw_fd(3) };
    listener.set_nonblocking(true).map_err(err)?;
    let queue = Arc::new(Mutex::new(Queue::load(prefix)?));
    let mut worker: Option<thread::JoinHandle<Result<()>>> = None;
    let mut idle = Instant::now();
    loop {
        if worker.as_ref().is_some_and(|j| j.is_finished()) {
            worker.take().unwrap().join().map_err(|_| "download thread stopped")??;
            idle = Instant::now();
        }
        if worker.is_none() && queue.lock().unwrap().busy() {
            let source = queue.clone();
            worker = Some(thread::spawn(move || queue::drain(&source)));
        }
        if worker.is_none() && idle.elapsed() >= Duration::from_secs(30) {
            return Ok(());
        }
        let mut fd = libc::pollfd {
            fd: 3,
            events: libc::POLLIN,
            revents: 0,
        };
        if unsafe { libc::poll(&mut fd, 1, 500) } < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err(e));
        }
        if fd.revents == 0 {
            continue;
        }
        match listener.accept() {
            Ok((stream, _)) => {
                idle = Instant::now();
                if let Err(e) = receive(&queue, stream) {
                    eprintln!("download request: {e}");
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::Interrupted => (),
            Err(e) => return Err(err(e)),
        }
    }
}
