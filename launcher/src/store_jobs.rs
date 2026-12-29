//! The Store's serial queue. On the handheld a socket-activated system service
//! owns it, so the launcher can quit while another app has the screen.

use crate::apps::{Kind, Library};
use crate::store::{Channel, DownloadControl, DroppedGzlError, Error, Progress, Store, UpdateStatus};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

#[derive(Deserialize, Serialize)]
pub enum Operation {
    /// Installs it from [`Request::channel`], else as [`Store::install`] chooses.
    Install(Kind),
    Upgrade(Box<UpdateStatus>),
    Remove,
    /// Makes the Store follow this channel for it.
    Channel(Channel),
    /// Downloads and installs one hosted `.gzla` DLC slot on an installed app.
    InstallAsset { name: String },
    /// Removes one optional hosted DLC slot from an installed app.
    RemoveAsset { name: String },
    /// Unpacks a `.gzl` archive dropped directly into `/media/tf1/apps/`.
    UnpackDroppedGzl,
}

#[derive(Deserialize, Serialize)]
pub struct Request {
    pub repo: String,
    pub id: String,
    pub name: String,
    pub operation: Operation,
    /// The channel an install is from; absent before channels, as on the socket then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<Channel>,
}

#[derive(Clone, Deserialize, PartialEq, Eq, Serialize)]
pub struct Job {
    pub repo: String,
    pub id: String,
    pub name: String,
    pub removing: bool,
    pub can_cancel: bool,
    pub cancelling: bool,
    pub progress: Option<Progress>,
    /// The channel it switches to, when that is the job.
    #[serde(default)]
    pub switching: Option<Channel>,
    /// Package kind for install/upgrade/asset jobs (`App`, `Service`, or `Runtime`);
    /// absent on older daemons or removal/channel jobs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<Kind>,
    /// True when this job unpacks a local `.gzl` archive dropped into `/media/tf1/apps/`.
    #[serde(default)]
    pub unpacking: bool,
}

impl From<&Request> for Job {
    fn from(request: &Request) -> Self {
        let removing = matches!(request.operation, Operation::Remove | Operation::RemoveAsset { .. });
        let unpacking = matches!(request.operation, Operation::UnpackDroppedGzl);
        let switching = match request.operation {
            Operation::Channel(channel) => Some(channel),
            _ => None,
        };
        let kind = match &request.operation {
            Operation::Install(kind) => Some(*kind),
            Operation::Upgrade(update) => Some(if update.is_runtime() {
                Kind::Runtime
            } else if update.kind.as_deref() == Some("service") {
                Kind::Service
            } else {
                Kind::App
            }),
            Operation::InstallAsset { .. } | Operation::UnpackDroppedGzl => Some(Kind::App),
            Operation::Remove | Operation::Channel(_) | Operation::RemoveAsset { .. } => None,
        };
        Self {
            repo: request.repo.clone(),
            id: request.id.clone(),
            name: request.name.clone(),
            removing,
            can_cancel: !removing && !unpacking && switching.is_none(),
            cancelling: false,
            progress: None,
            switching,
            kind,
            unpacking,
        }
    }
}

#[derive(Deserialize, Serialize)]
pub struct Finished {
    pub job: Job,
    pub updated: bool,
    pub result: Result<Kind, Error>,
}

#[derive(Default, Deserialize, Serialize)]
pub struct Snapshot {
    pub active: Option<Job>,
    pub waiting: Vec<Job>,
    pub finished: Vec<Finished>,
}

struct Active {
    job: Job,
    control: DownloadControl,
}

#[derive(Default)]
struct State {
    working: bool,
    active: Option<Active>,
    waiting: VecDeque<Request>,
    finished: Vec<Finished>,
}

#[derive(Clone)]
pub struct Queue {
    state: Arc<Mutex<State>>,
    prefix: PathBuf,
    store: Option<Store>,
}

impl Queue {
    pub fn new(prefix: PathBuf, store: Option<Store>) -> Self {
        Self { state: Arc::default(), prefix, store }
    }

    pub fn submit(&self, requests: Vec<Request>) -> Vec<Job> {
        let mut state = self.state.lock().unwrap();
        let mut accepted = Vec::new();
        for request in requests {
            if state.active.as_ref().is_some_and(|active| active.job.id == request.id)
                || state.waiting.iter().any(|waiting| waiting.id == request.id)
            {
                continue;
            }
            accepted.push(Job::from(&request));
            state.waiting.push_back(request);
        }
        if !state.working && !accepted.is_empty() {
            state.working = true;
            let queue = self.clone();
            std::thread::spawn(move || queue.run());
        }
        accepted
    }

    pub fn cancel(&self, id: &str) {
        let mut state = self.state.lock().unwrap();
        if let Some(active) = state.active.as_ref().filter(|active| active.job.id == id && active.job.can_cancel) {
            active.control.cancel();
        } else if let Some(index) = state
            .waiting
            .iter()
            .position(|job| job.id == id && !matches!(job.operation, Operation::Remove | Operation::RemoveAsset { .. }))
        {
            if let Some(request) = state.waiting.remove(index) {
                state.finished.push(Finished { job: Job::from(&request), updated: false, result: Err(Error::Cancelled) });
            }
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        let mut state = self.state.lock().unwrap();
        let active = state.active.as_ref().map(|active| {
            let mut job = active.job.clone();
            job.can_cancel = job.can_cancel && active.control.can_cancel();
            job.cancelling = active.control.cancelled();
            job
        });
        Snapshot {
            active,
            waiting: state.waiting.iter().map(Job::from).collect(),
            finished: std::mem::take(&mut state.finished),
        }
    }

    fn run(&self) {
        let library = Library::new(self.prefix.clone());
        loop {
            let (request, job, control) = {
                let mut state = self.state.lock().unwrap();
                let Some(request) = state.waiting.pop_front() else {
                    state.working = false;
                    return;
                };
                let job = Job::from(&request);
                let control = DownloadControl::default();
                state.active = Some(Active { job: job.clone(), control: control.clone() });
                (request, job, control)
            };
            let store = self.store.clone().unwrap_or_else(|| Store::new(&library)).with_control(control.clone());
            let mut progress = |progress| {
                if let Some(active) = self.state.lock().unwrap().active.as_mut() {
                    active.job.progress = Some(progress);
                }
            };
            let updated = matches!(request.operation, Operation::Upgrade(_));
            let _power_lease = matches!(
                request.operation,
                Operation::Install(_)
                    | Operation::Upgrade(_)
                    | Operation::InstallAsset { .. }
                    | Operation::UnpackDroppedGzl
            )
            .then(hold_power_awake)
            .flatten();
            let result = match request.operation {
                Operation::Install(kind) => store.install_expecting(&library, &request.repo, &request.id, kind, request.channel, &mut progress)
                    .map(|app| app.manifest.kind()),
                Operation::Upgrade(update) => store.upgrade(&library, &update, &mut progress).map(|app| app.manifest.kind()),
                Operation::Remove => store.uninstall(&library, &request.id),
                Operation::Channel(channel) => store.set_channel(&library, &request.id, channel),
                Operation::InstallAsset { name } => store
                    .install_asset(&library, &request.id, &name, &mut progress)
                    .and_then(|_| library.get(&request.id).map(|a| a.manifest.kind()).map_err(Error::Other)),
                Operation::RemoveAsset { name } => store
                    .remove_asset(&library, &request.id, &name)
                    .and_then(|_| library.get(&request.id).map(|a| a.manifest.kind()).map_err(Error::Other)),
                Operation::UnpackDroppedGzl => store
                    .unpack_dropped_gzl_with_progress(&library, &request.id, &mut progress)
                    .map(|app| app.manifest.kind())
                    .map_err(|err| match err {
                        DroppedGzlError::MissingRuntimeOffline { runtimes, detail } => {
                            Error::MissingRuntimeOffline { runtimes, detail }
                        }
                        DroppedGzlError::Failed(msg) => Error::Other(msg),
                    }),
            };
            let mut state = self.state.lock().unwrap();
            let result = if control.cancelled() { Err(Error::Cancelled) } else { result };
            state.finished.push(Finished { job, updated, result });
            state.active = None;
        }
    }
}

/// Holds `gizlet-power`'s `awake` lease for the duration of one Store download/install
/// job so idle sleep does not interrupt long downloads or package unpacking.
#[cfg(all(feature = "gizlet-os", target_os = "linux"))]
fn hold_power_awake() -> Option<std::os::unix::net::UnixStream> {
    use std::io::Write;
    let mut stream = std::os::unix::net::UnixStream::connect("/run/gizlet/power.sock").ok()?;
    let _ = stream.set_write_timeout(Some(std::time::Duration::from_millis(200)));
    stream.write_all(b"awake\n").ok()?;
    Some(stream)
}

#[cfg(not(all(feature = "gizlet-os", target_os = "linux")))]
fn hold_power_awake() -> Option<()> {
    None
}

#[cfg(any(all(feature = "gizlet-os", target_os = "linux"), all(test, unix)))]
mod socket;

#[cfg(all(feature = "gizlet-os", target_os = "linux"))]
pub use socket::{serve, Remote};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_keep_the_format_from_before_channels() {
        // What clients of the socket sent before channels still reads, as an install from no channel in particular.
        let old: Request = serde_json::from_str(r#"{"repo": "github.com/fixture/static", "id": "dev.gizlet.test-static", "name": "Static", "operation": {"Install": "App"}}"#).unwrap();
        assert!(matches!(old.operation, Operation::Install(Kind::App)) && old.channel.is_none());
        // An install from dev names it beside the operation; one without a channel is written as before.
        let dev = Request { repo: "github.com/a/b".into(), id: "dev.a.b".into(), name: "B".into(), operation: Operation::Install(Kind::App), channel: Some(Channel::Dev) };
        let written = serde_json::to_value(&dev).unwrap();
        assert_eq!(written["operation"], serde_json::json!({ "Install": "App" }));
        assert_eq!(written["channel"], "dev");
        let plain = Request { channel: None, ..dev };
        assert!(serde_json::to_value(&plain).unwrap().get("channel").is_none());
        let switch: Request = serde_json::from_value(serde_json::json!({ "repo": "github.com/a/b", "id": "dev.a.b", "name": "B", "operation": { "Channel": "stable" } })).unwrap();
        assert_eq!(Job::from(&switch).switching, Some(Channel::Stable));
        assert_eq!(Job::from(&switch).kind, None);
        assert_eq!(Job::from(&plain).kind, Some(Kind::App));
        let legacy_job: Job = serde_json::from_value(serde_json::json!({
            "repo": "github.com/a/b",
            "id": "dev.a.b",
            "name": "B",
            "removing": false,
            "can_cancel": true,
            "cancelling": false,
            "progress": null
        })).unwrap();
        assert_eq!(legacy_job.kind, None);
    }
}
