//! The FN menu reads only the worker's public progress fields, never its
//! job files. Both status.json and the supervisor connections are root-only.
#![cfg_attr(not(all(target_os = "linux", feature = "gizlet-os")), allow(dead_code))]

use gizlet_launcher::{apps, parental::Parental, profiles::Profiles};
use serde::Deserialize;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::time::{Duration, Instant};

#[derive(Deserialize)]
struct Snapshot {
    active: Option<Job>,
    waiting: Vec<Job>,
}

#[derive(Deserialize)]
struct Job {
    id: String,
    app_id: String,
    scope: String,
    profile_id: Option<String>,
    label: String,
    state: String,
    done_bytes: u64,
    total_bytes: u64,
    settled_items: u64,
    total_items: u64,
    #[serde(default)]
    cancelling: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Download {
    pub id: String,
    pub app_id: String,
    pub title: String,
    pub detail: String,
    pub percent: Option<u8>,
    pub cancelling: bool,
    pub installed: bool,
}

fn current(prefix: &Path, zh: bool) -> Option<Download> {
    let data = fs::read(prefix.join("device/downloads/status.json")).ok()?;
    let snapshot: Snapshot = serde_json::from_slice(&data).ok()?;
    let profile = Profiles::new(prefix.to_owned()).current_id().ok()?;
    let parental = Parental::read(&Parental::path_in(prefix)).ok()?;
    let mut visible = snapshot.active.into_iter().chain(snapshot.waiting).filter(|job| {
        let in_profile = match (job.scope.as_str(), job.profile_id.as_ref()) {
            ("shared", None) => true,
            ("save", Some(owner)) => owner == &profile,
            _ => false,
        };
        in_profile
            && matches!(job.state.as_str(), "pending" | "downloading")
            && job.id.strip_prefix("dl-").is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit()))
            && apps::is_valid_id(&job.app_id)
            && parental.allowed(&profile, &job.app_id)
    });
    let job = visible.next()?;
    let waiting = visible.count();
    let manifest = fs::read_to_string(prefix.join("device/packages/apps").join(&job.app_id).join(apps::MANIFEST))
        .ok()
        .and_then(|text| apps::Manifest::parse(&text).ok())
        .filter(|m| m.id == job.app_id && m.kind() == apps::Kind::App);
    let name = manifest.as_ref().map_or(job.app_id.as_str(), |m| m.name_for(if zh { "zh-CN" } else { "en" }));
    let title = if job.label.is_empty() { name.to_owned() } else { format!("{name} · {}", job.label) };
    let mut detail = match (job.cancelling, job.state.as_str(), zh) {
        (true, _, true) => "正在取消",
        (true, _, false) => "Cancelling",
        (_, "pending", true) => "等待下载",
        (_, "pending", false) => "Waiting to download",
        (_, _, true) => "后台下载中",
        (_, _, false) => "Downloading",
    }
    .to_owned();
    if job.total_items > 1 {
        detail.push_str(&format!(" · {} / {}", job.settled_items, job.total_items));
    }
    if waiting != 0 {
        detail.push_str(&if zh { format!(" · 排队 {waiting} 项") } else { format!(" · {waiting} queued") });
    }
    let percent = (job.total_bytes != 0)
        .then(|| (u128::from(job.done_bytes.min(job.total_bytes)) * 100 / u128::from(job.total_bytes)) as u8);
    Some(Download {
        id: job.id,
        app_id: job.app_id,
        title,
        detail,
        percent,
        cancelling: job.cancelling,
        installed: manifest.is_some(),
    })
}

/// Runs only while FN is open. No file I/O, child process or blocking wait on
/// the input/render thread. Closing FN drops the command sender.
pub struct Watch {
    pub updates: Receiver<Option<Download>>,
    pub cancel: SyncSender<String>,
}

impl Watch {
    pub fn start(prefix: PathBuf, zh: bool) -> Self {
        Self::spawn(prefix, zh, |id| {
            let mut cmd = Command::new("/usr/bin/gizlet");
            cmd.args(["download", "cancel", id])
                .stdin(Stdio::null())
                .stdout(Stdio::null());
            let status = gizlet_launcher::process::isolate_child(&mut cmd).status();
            if !status.is_ok_and(|s| s.success()) {
                eprintln!("system ui: could not cancel download {id}");
            }
        })
    }

    fn spawn(prefix: PathBuf, zh: bool, cancel_job: impl Fn(&str) + Send + 'static) -> Self {
        let (tx, updates) = mpsc::sync_channel(1);
        let (cancel, commands) = mpsc::sync_channel::<String>(1);
        std::thread::spawn(move || loop {
            // Even if FN closed since the last read, drain an accepted X press.
            let _ = tx.try_send(current(&prefix, zh));
            match commands.recv_timeout(Duration::from_millis(200)) {
                Ok(id) => cancel_job(&id),
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        });
        Self { updates, cancel }
    }
}

/// (control connection, app ID, PID), outermost first.
pub type Foreground = Vec<(u64, String, u32)>;

/// After explicit confirmation, unwind only the supervisors that were shown.
/// start.sh clears any launch request before restarting the Launcher, so wait
/// for its `watch` before asking it to hand the screen to the download's app.
pub struct Switch {
    pub target: String,
    approved: Foreground,
    asked: Option<u64>,
    deadline: Instant,
}

#[derive(Debug, PartialEq)]
pub enum Step {
    Wait,
    Exit(u64),
    Launch,
    Done,
}

impl Switch {
    pub fn new(target: String, approved: Foreground) -> Self {
        Self { target, approved, asked: None, deadline: Instant::now() + Duration::from_secs(15) }
    }

    pub fn step(&mut self, foreground: &Foreground, launcher: bool) -> Step {
        if Instant::now() >= self.deadline || !self.approved.starts_with(foreground) {
            return Step::Done;
        }
        match foreground.last() {
            Some((_, id, _)) if *id == self.target => Step::Done,
            Some((conn, _, _)) if self.asked != Some(*conn) => {
                self.asked = Some(*conn);
                Step::Exit(*conn)
            }
            None if launcher => Step::Launch,
            _ => Step::Wait,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("fn-download-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("device/downloads")).unwrap();
        Profiles::new(root.clone()).create("Reader").unwrap();
        root
    }

    #[test]
    fn private_and_disallowed_jobs_are_hidden_even_from_the_queue_count() {
        let root = fixture("visible");
        let profile = Profiles::new(root.clone()).current_id().unwrap();
        let path = root.join("device/downloads/status.json");
        assert_eq!(current(&root, true), None);
        fs::write(&path, b"{").unwrap();
        assert_eq!(current(&root, true), None);
        let dir = root.join("device/packages/apps/io.gizlet.shelf");
        fs::create_dir_all(&dir).unwrap();
        let manifest = json!({"id":"io.gizlet.shelf", "name":"Books", "names":{"zh-CN":"书架"},
            "entry":"app", "target":"aarch64-unknown-linux-gnu", "tier":"lite", "version":"1"});
        fs::write(dir.join(apps::MANIFEST), manifest.to_string()).unwrap();
        let book = json!({"id":"dl-01", "app_id":"io.gizlet.shelf", "scope":"shared", "state":"downloading",
            "label":"RAZ", "done_bytes":62, "total_bytes":100, "settled_items":18, "total_items":30});
        let mut private = book.clone();
        private["id"] = json!("dl-02");
        private["scope"] = json!("save");
        private["profile_id"] = json!("other-profile");
        let mut mine = private.clone();
        mine["id"] = json!("dl-03");
        mine["profile_id"] = json!(profile);
        mine["state"] = json!("pending");
        mine["total_bytes"] = json!(0);
        let mut forbidden = mine.clone();
        forbidden["id"] = json!("dl-04");
        forbidden["app_id"] = json!("io.gizlet.game");
        let mut parental = Parental::default();
        parental.set_pin("1234").unwrap();
        parental.set_child(&profile, true);
        parental.set_allowed(&profile, "io.gizlet.shelf", true);
        parental.save(&Parental::path_in(&root)).unwrap();
        let write = |snapshot: serde_json::Value| fs::write(&path, snapshot.to_string()).unwrap();
        write(json!({"active":book, "waiting":[private, mine, forbidden]}));
        let shown = current(&root, true).unwrap();
        assert!(shown.installed);
        assert_eq!(shown.title, "书架 · RAZ");
        assert_eq!(shown.detail, "后台下载中 · 18 / 30 · 排队 1 项");
        assert_eq!(shown.percent, Some(62));
        write(json!({"active":private, "waiting":[forbidden, mine]}));
        let shown = current(&root, false).unwrap();
        assert_eq!(shown.id, "dl-03");
        assert_eq!(shown.percent, None);
        assert_eq!(shown.title, "Books · RAZ");
        write(json!({"active":private, "waiting":[forbidden]}));
        assert_eq!(current(&root, false), None);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn watch_follows_waiting_progress_and_removal_and_keeps_the_cancel_id() {
        let root = fixture("watch");
        let path = root.join("device/downloads/status.json");
        let mut job = json!({"id":"dl-aa", "app_id":"io.gizlet.shelf", "scope":"shared", "state":"pending",
            "label":"RAZ", "done_bytes":0, "total_bytes":100, "settled_items":0, "total_items":1});
        let write =
            |snapshot: serde_json::Value| gizlet_launcher::write_atomic(&path, snapshot.to_string().as_bytes()).unwrap();
        write(json!({"active":null, "waiting":[job]}));
        let (tx, rx) = mpsc::channel();
        let watch = Watch::spawn(root.clone(), false, move |id| tx.send(id.to_owned()).unwrap());
        let receive = || watch.updates.recv_timeout(Duration::from_secs(2)).unwrap();
        let waiting = receive().unwrap();
        assert_eq!(waiting.detail, "Waiting to download");
        assert!(!waiting.installed);
        job["state"] = json!("downloading");
        job["done_bytes"] = json!(u64::MAX);
        write(json!({"active":job, "waiting":[]}));
        // A slow test runner may still have a waiting frame in the channel.
        assert!((0..4).any(|_| receive().unwrap().percent == Some(100)));
        watch.cancel.try_send(waiting.id).unwrap();
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), "dl-aa");
        write(json!({"active":null, "waiting":[], "history":[job]}));
        if receive().is_some() {
            assert_eq!(receive(), None);
        }
        drop(watch);
        assert!(matches!(rx.recv_timeout(Duration::from_secs(2)), Err(mpsc::RecvTimeoutError::Disconnected)));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn switching_waits_for_launcher_and_only_exits_confirmed_supervisors() {
        let mut fg = vec![(1, "io.game".into(), 100), (2, "io.nested".into(), 101)];
        let mut switch = Switch::new("io.books".into(), fg.clone());
        assert_eq!(switch.step(&fg, false), Step::Exit(2));
        assert_eq!(switch.step(&fg, false), Step::Wait);
        fg.pop();
        assert_eq!(switch.step(&fg, false), Step::Exit(1));
        fg.clear();
        assert_eq!(switch.step(&fg, false), Step::Wait);
        assert_eq!(switch.step(&fg, true), Step::Launch);
        let mut nested = vec![(1, "io.game".into(), 100), (2, "io.nested".into(), 101)];
        let mut resume = Switch::new("io.game".into(), nested.clone());
        assert_eq!(resume.step(&nested, false), Step::Exit(2));
        nested.pop();
        assert_eq!(resume.step(&nested, false), Step::Done);
        assert_eq!(switch.step(&vec![(1, "io.game".into(), 102)], false), Step::Done);
        switch.deadline = Instant::now();
        assert_eq!(switch.step(&fg, true), Step::Done);
    }
}
