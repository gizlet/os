use super::{engine, power, storage, Actor, Result};
use crate::apps::Library;
use gizlet_base::write_atomic;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Job {
    pub id: String,
    pub app_id: String,
    pub profile_id: Option<String>,
    scope: String,
    dedup_key: String,
    kind: String,
    label: String,
    dest: String,
    high: bool,
    state: String,
    done_bytes: u64,
    total_bytes: u64,
    settled_items: u64,
    total_items: u64,
    cancelling: bool,
    error: Option<String>,
}

impl Job {
    pub fn visible(&self, actor: &Actor) -> bool {
        actor.app.as_ref().is_none_or(|id| id == &self.app_id)
            && actor
                .profile
                .as_ref()
                .is_none_or(|p| self.profile_id.as_ref().is_none_or(|owner| owner == p))
    }

    fn live(&self) -> bool {
        matches!(self.state.as_str(), "pending" | "downloading")
    }

    fn valid(&self) -> bool {
        self.id.starts_with("dl-")
            && self.id[3..].bytes().all(|b| b.is_ascii_hexdigit())
            && gizlet_base::names::is_valid_id(&self.app_id)
            && storage::relative(&self.dest)
            && match (&self.profile_id, self.scope.as_str()) {
                (None, "shared") => true,
                (Some(p), "save") => gizlet_base::profiles::is_valid_id(p),
                _ => false,
            }
    }

    fn persist(&self, root: &Path) -> Result<()> {
        let path = root.join("jobs").join(format!("{}.json", self.id));
        write_atomic(&path, &serde_json::to_vec(self).map_err(super::err)?).map_err(super::err)
    }

    fn cleanup(&self, root: &Path, shared_root: Option<&Path>) {
        let _ = fs::remove_file(root.join("jobs").join(format!("{}.spec", self.id)));
        let _ = storage::discard(&root.join("staging").join(&self.id));
        if let Some(sr) = shared_root {
            let _ = storage::discard(&sr.join("staging").join(&self.id));
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Snapshot {
    revision: u64,
    pub active: Option<Job>,
    pub waiting: Vec<Job>,
    history: Vec<Job>,
}

impl Snapshot {
    pub fn filtered(&self, actor: &Actor) -> Value {
        let active = self.active.as_ref().filter(|j| j.visible(actor));
        let waiting: Vec<_> = self.waiting.iter().filter(|j| j.visible(actor)).collect();
        let history: Vec<_> = self.history.iter().filter(|j| j.visible(actor)).collect();
        let failures: Vec<_> = history.iter().filter(|j| j.state == "failed").collect();
        let settled: u64 = history.iter().chain(active.iter()).map(|j| j.settled_items).sum();
        json!({"revision":self.revision, "active":active,"waiting":waiting,"finished":history.len(),
            "settled":settled, "recent_failures":failures, "history":history})
    }

    pub fn find(&self, actor: &Actor, id: &str) -> Result<Value> {
        self.active
            .iter()
            .chain(&self.waiting)
            .chain(&self.history)
            .find(|j| j.id == id && j.visible(actor))
            .map(|j| json!(j))
            .ok_or_else(|| "unknown download".into())
    }
}

pub(super) struct Queue {
    root: PathBuf,
    prefix: PathBuf,
    jobs: Vec<Job>,
    revision: u64,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_micros() as u64
}

/// Returns the bulk staging/promoting root for background downloads.
/// `shared` jobs (targeting `/media/tf1/shared/<app_id>`) stage on TF1 `p4` when active so
/// multi-GiB downloads never exhaust the capped `p3` ext4 system partition, while private
/// per-profile `save` jobs and all `jobs/*.json` / `jobs/*.spec` metadata remain on `p3`.
pub fn bulk_root_for(prefix: &Path, tf1: Option<&crate::storage_v2::Tf1Volume>, shared: bool) -> PathBuf {
    if shared {
        if let Some(tf1) = tf1 {
            return tf1.staging_root().join("downloads");
        }
    }
    prefix.join("device/downloads")
}

fn shared_bulk_root(prefix: &Path) -> Option<PathBuf> {
    crate::storage_v2::detect_tf1(prefix).map(|tf1| tf1.staging_root().join("downloads"))
}

impl Queue {
    pub fn load(prefix: &Path) -> Result<Self> {
        let root = prefix.join("device/downloads");
        let shared_root = shared_bulk_root(prefix);
        let mut jobs = vec![];
        for folder in ["jobs", "staging", "promoting"] {
            fs::create_dir_all(root.join(folder)).map_err(super::err)?;
        }
        if let Some(sr) = &shared_root {
            for folder in ["staging", "promoting"] {
                fs::create_dir_all(sr.join(folder)).map_err(super::err)?;
            }
            storage::recover_swap(&sr.join("promoting")).map_err(super::err)?;
            storage::discard(&sr.join("promoting/next")).map_err(super::err)?;
        }
        for file in fs::read_dir(root.join("jobs")).map_err(super::err)? {
            let path = file.map_err(super::err)?.path();
            if path.extension().is_none_or(|s| s != "json") {
                continue;
            }
            let Ok(mut job) = serde_json::from_slice::<Job>(&fs::read(&path).map_err(super::err)?) else {
                continue;
            };
            if !job.valid() || path.file_stem() != Some(job.id.as_ref()) {
                continue;
            }
            if job.cancelling {
                job.state = "cancelled".into();
                job.cancelling = false;
                job.persist(&root)?;
            }
            if job.live() {
                job.state = "pending".into();
            } else {
                job.cleanup(&root, shared_root.as_deref());
            }
            jobs.push(job);
        }
        jobs.sort_by(|a, b| a.id.cmp(&b.id));
        storage::recover_swap(&root.join("promoting")).map_err(super::err)?;
        storage::discard(&root.join("promoting/next")).map_err(super::err)?;
        storage::discard(&root.join("cleared")).map_err(super::err)?;
        // A watch may survive a worker restart and wall-clock corrections.
        let revision = super::status(prefix).map(|s| s.revision).unwrap_or(0).max(now());
        let mut queue = Queue {
            root,
            prefix: prefix.into(),
            jobs,
            revision,
        };
        queue.publish()?;
        Ok(queue)
    }

    pub fn snapshot(&self) -> Snapshot {
        let mut status = Snapshot {
            revision: self.revision,
            ..Snapshot::default()
        };
        for j in &self.jobs {
            match j.state.as_str() {
                "pending" => status.waiting.push(j.clone()),
                "downloading" => status.active = Some(j.clone()),
                _ => status.history.push(j.clone()),
            }
        }
        status.waiting.sort_by_key(|j| !j.high);
        status
    }

    fn publish(&mut self) -> Result<()> {
        while self.jobs.iter().filter(|j| !j.live()).count() > 20 {
            let old = self.jobs.remove(self.jobs.iter().position(|j| !j.live()).unwrap());
            let _ = fs::remove_file(self.root.join("jobs").join(format!("{}.json", old.id)));
        }
        self.revision = self.revision.saturating_add(1);
        write_atomic(
            &self.root.join("status.json"),
            &serde_json::to_vec(&self.snapshot()).map_err(super::err)?,
        )
        .map_err(super::err)
    }

    pub fn submit(&mut self, actor: &Actor, spec: Value) -> Result<Value> {
        let id = actor.app.as_deref().ok_or("application ID required")?;
        if !gizlet_base::names::is_valid_id(id) || spec.get("app_id").is_some_and(|v| v != id) {
            return Err("wrong application".into());
        }
        let scope = spec
            .get("scope")
            .map_or(Some("shared"), Value::as_str)
            .ok_or("invalid scope")?;
        let profile_id = match scope {
            "shared" => None,
            "save" => Some(actor.profile.clone().ok_or("missing profile")?),
            _ => return Err("invalid scope".into()),
        };
        let key = spec["dedup_key"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 1024)
            .ok_or("invalid dedup_key")?;
        let dest = spec["dest"].as_str().filter(|s| storage::relative(s)).ok_or("invalid dest")?;
        let label = spec["label"].as_str().unwrap_or(key);
        if label.len() > 1024 || label.chars().any(char::is_control) {
            return Err("invalid label".into());
        }
        engine::validate(&spec)?;
        if let Some(j) = self
            .jobs
            .iter()
            .find(|j| j.live() && !j.cancelling && j.app_id == id && j.profile_id == profile_id && j.dedup_key == key)
        {
            return Ok(json!({"job_id":j.id}));
        }
        if self.jobs.len() >= 276 {
            return Err("download queue full".into());
        }
        let sequence = self
            .jobs
            .last()
            .and_then(|j| u64::from_str_radix(&j.id[3..], 16).ok())
            .unwrap_or(0);
        let job = Job {
            id: format!("dl-{:016x}", now().max(sequence.saturating_add(1))),
            app_id: id.into(),
            profile_id,
            scope: scope.into(),
            dedup_key: key.into(),
            dest: dest.into(),
            label: label.into(),
            kind: spec["kind"].as_str().ok_or("missing kind")?.into(),
            high: spec["priority"] == "high",
            done_bytes: 0,
            total_bytes: 0,
            settled_items: 0,
            total_items: spec["items"].as_array().map_or(1, |a| a.len() as u64),
            state: "pending".into(),
            cancelling: false,
            error: None,
        };
        if !job.valid() {
            return Err("invalid job".into());
        }
        let payload = self.root.join("jobs").join(format!("{}.spec", job.id));
        write_atomic(&payload, &serde_json::to_vec(&spec).map_err(super::err)?).map_err(super::err)?;
        if let Err(e) = job.persist(&self.root) {
            let _ = fs::remove_file(payload);
            return Err(e);
        }
        let reply = json!({"job_id":job.id});
        self.jobs.push(job);
        self.publish()?;
        Ok(reply)
    }

    pub fn cancel(&mut self, actor: &Actor, id: &str) -> Result<Value> {
        let job = self
            .jobs
            .iter_mut()
            .find(|j| j.id == id && j.visible(actor))
            .ok_or("unknown download")?;
        if job.live() {
            let mut change = job.clone();
            if job.state == "pending" {
                change.state = "cancelled".into();
            } else {
                change.cancelling = true;
            }
            change.persist(&self.root)?;
            *job = change;
            if !job.live() {
                let shared_root = shared_bulk_root(&self.prefix);
                job.cleanup(&self.root, shared_root.as_deref());
            }
            self.publish()?;
        }
        Ok(json!({"job_id":id}))
    }

    pub fn clear(&mut self, id: &str) -> Result<Value> {
        if !gizlet_base::names::is_valid_id(id) {
            return Err("invalid application ID".into());
        }
        let ids: Vec<_> = self
            .jobs
            .iter()
            .filter(|j| j.live() && j.app_id == id && j.scope == "shared")
            .map(|j| j.id.clone())
            .collect();
        for job in ids {
            self.cancel(&Actor::default(), &job)?;
        }
        let library = Library::new(self.prefix.clone());
        let dir = library.shared_rw(id);
        if dir.try_exists().map_err(super::err)? {
            let trash = library
                .shared_root_rw()
                .join(format!(".cleared-{id}-{}", std::process::id()));
            storage::discard(&trash).map_err(super::err)?;
            fs::rename(&dir, &trash).map_err(super::err)?;
            let owner = gizlet_base::users::uid_of(&self.prefix, id).map(gizlet_base::users::Credentials::app);
            library.prepare_shared(id, owner.as_ref()).map_err(super::err)?;
            storage::discard(&trash).map_err(super::err)?;
        }
        Ok(json!({"cleared":id}))
    }

    pub fn busy(&self) -> bool {
        self.jobs.iter().any(Job::live)
    }

    pub(super) fn take(&mut self) -> Result<Option<Job>> {
        let Some(job) = self.jobs.iter_mut().filter(|j| j.state == "pending").min_by_key(|j| !j.high) else {
            return Ok(None);
        };
        job.state = "downloading".into();
        job.persist(&self.root)?;
        let picked = job.clone();
        self.publish()?;
        Ok(Some(picked))
    }

    fn finish(&mut self, job: &Job, result: Result<()>) -> Result<()> {
        let index = self.jobs.iter().position(|j| j.id == job.id).unwrap();
        let mut finished = self.jobs[index].clone();
        finished.state = if finished.cancelling {
            "cancelled"
        } else if let Err(error) = result {
            finished.error = Some(error.chars().take(512).collect());
            "failed"
        } else {
            "completed"
        }
        .into();
        finished.cancelling = false;
        finished.persist(&self.root)?;
        let shared_root = shared_bulk_root(&self.prefix);
        finished.cleanup(&self.root, shared_root.as_deref());
        self.jobs[index] = finished;
        self.publish()
    }
}

pub(super) fn drain(queue: &Mutex<Queue>) -> Result<()> {
    let mut lease = None;
    loop {
        let job = queue.lock().unwrap().take()?;
        let Some(job) = job else { return Ok(()) };
        lease.get_or_insert_with(power::hold);
        let result = execute(queue, &job);
        queue.lock().unwrap().finish(&job, result)?;
    }
}

fn execute(queue: &Mutex<Queue>, job: &Job) -> Result<()> {
    let (root, prefix) = {
        let q = queue.lock().unwrap();
        (q.root.clone(), q.prefix.clone())
    };
    let target = match &job.profile_id {
        Some(p) => storage::save(&prefix, p, &job.app_id),
        None => Library::new(prefix.clone()).shared_rw(&job.app_id),
    };
    // Never recreate a deleted profile or redirect its writes to the current one.
    if !fs::symlink_metadata(&target).is_ok_and(|m| m.is_dir()) {
        return Err("target no longer available".into());
    }
    let payload = fs::read(root.join("jobs").join(format!("{}.spec", job.id))).map_err(super::err)?;
    let spec: Value = serde_json::from_slice(&payload).map_err(super::err)?;
    engine::validate(&spec)?;
    let tf1 = crate::storage_v2::detect_tf1(&prefix);
    let bulk_root = bulk_root_for(&prefix, tf1.as_ref(), job.profile_id.is_none());
    let stage = bulk_root.join("staging").join(&job.id);
    let promoting = bulk_root.join("promoting");
    fs::create_dir_all(&stage).map_err(super::err)?;
    fs::create_dir_all(&promoting).map_err(super::err)?;
    let last = std::cell::Cell::new(Instant::now());
    let progress = |done, total, settled, count| {
        let mut q = queue.lock().unwrap();
        let current = q.jobs.iter_mut().find(|j| j.id == job.id).unwrap();
        if current.cancelling {
            return false;
        }
        let update = current.settled_items != settled || last.get().elapsed() >= Duration::from_millis(200);
        current.done_bytes = done;
        current.total_bytes = total;
        current.settled_items = settled;
        current.total_items = count;
        if update {
            if let Err(e) = q.publish() {
                eprintln!("download snapshot: {e}");
            }
            last.set(Instant::now());
        }
        true
    };
    let cancelled = |q: &Queue| !q.jobs.iter().any(|j| j.id == job.id && !j.cancelling);
    let commit = |src: &Path, dest: &Path| {
        let q = queue.lock().unwrap();
        if cancelled(&q) {
            return Err("cancelled".into());
        }
        storage::commit(&target, &promoting, src, dest).map_err(super::err)
    };
    for attempt in 0..=6 {
        let result = engine::run(&spec, &stage, &progress, &commit);
        if attempt == 6 || !result.as_ref().is_err_and(|e| e.starts_with("network:")) {
            return result;
        }
        for _ in 0..(10 << attempt) {
            if cancelled(&queue.lock().unwrap()) {
                return Err("cancelled".into());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    unreachable!()
}
