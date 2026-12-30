use super::{Offer, Progress};
use serde::{Deserialize, Serialize};

#[cfg(all(feature = "gizlet-os", target_os = "linux"))]
use serde::de::DeserializeOwned;
#[cfg(all(feature = "gizlet-os", target_os = "linux"))]
use std::{io::{self, Write}, net::Shutdown, os::unix::net::UnixStream, path::Path, time::Duration};

#[cfg(all(feature = "gizlet-os", target_os = "linux"))]
const SOCKET: &str = "/run/gizlet-ota-jobs.sock";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Job {
    pub tag: String,
    pub host: String,
    pub state: State,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum State {
    Working { phase: Progress, cancelling: bool },
    Cancelled,
    Staged,
    Failed(super::Error),
}

#[cfg(all(feature = "gizlet-os", target_os = "linux"))]
#[derive(Deserialize, Serialize)]
enum Request {
    Start {
        tag: String,
        host: String,
        #[serde(default)]
        mirror: Option<String>,
    },
    Cancel,
    Snapshot,
}

#[cfg(all(feature = "gizlet-os", target_os = "linux"))]
fn write(stream: &mut UnixStream, value: &impl Serialize) -> io::Result<()> {
    stream.write_all(&serde_json::to_vec(value)?)?;
    stream.shutdown(Shutdown::Write)
}

#[cfg(all(feature = "gizlet-os", target_os = "linux"))]
fn deadlines(stream: &UnixStream) -> io::Result<()> {
    let timeout = Some(Duration::from_millis(750));
    stream.set_read_timeout(timeout)?;
    stream.set_write_timeout(timeout)
}

#[cfg(all(feature = "gizlet-os", target_os = "linux"))]
fn send<Response: DeserializeOwned>(request: Request) -> Result<Response, String> {
    let exchange = || {
        let mut stream = UnixStream::connect(SOCKET)?;
        deadlines(&stream)?;
        write(&mut stream, &request)?;
        Ok::<_, io::Error>(serde_json::from_reader(stream)?)
    };
    exchange().map_err(|error| format!("Update service: {error}"))
}

#[cfg(all(feature = "gizlet-os", target_os = "linux"))]
pub fn start(offer: &Offer, host: &str) -> Result<Job, super::Error> {
    if !Path::new(SOCKET).exists() {
        let mut command = std::process::Command::new("/usr/bin/systemd-run");
        command.args([
            "--quiet", "--service-type=exec", "--unit=gizlet-ota-jobs",
            "--property=Nice=10", "--property=IOSchedulingClass=idle",
            "--socket-property=SocketMode=0600", "--socket-property=RemoveOnStop=yes",
            "--socket-property=ListenStream=/run/gizlet-ota-jobs.sock",
            "--expand-environment=no",
        ]);
        if let Some(mirror) = std::env::var_os(gizlet_base::sites::MIRROR_ENV) {
            let mut assignment = std::ffi::OsString::from("--setenv=GIZLET_MIRROR=");
            assignment.push(mirror);
            command.arg(assignment);
        }
        let output = gizlet_base::process::isolate_child(command.args(["/usr/bin/gizlet", "ota-worker"]))
            .output().map_err(|error| super::Error::Other(format!("Cannot start update service: {error}")))?;
        if !output.status.success() && !Path::new(SOCKET).exists() {
            return Err(super::Error::Other(format!(
                "Cannot start update service: {}",
                String::from_utf8_lossy(&output.stderr).trim(),
            )));
        }
    }
    send::<Result<Job, super::Error>>(Request::Start {
        tag: offer.tag.clone(),
        host: host.into(),
        mirror: gizlet_base::sites::env_override(),
    })
    .map_err(super::Error::Other)?
}

#[cfg(not(all(feature = "gizlet-os", target_os = "linux")))]
pub fn start(_: &Offer, _: &str) -> Result<Job, super::Error> {
    Err(super::Error::Other("OTA requires Gizlet OS".into()))
}

#[cfg(all(feature = "gizlet-os", target_os = "linux"))]
pub fn cancel() -> Result<bool, String> {
    send(Request::Cancel)
}

#[cfg(not(all(feature = "gizlet-os", target_os = "linux")))]
pub fn cancel() -> Result<bool, String> {
    Ok(false)
}

#[cfg(all(feature = "gizlet-os", target_os = "linux"))]
pub fn snapshot() -> Result<Option<Job>, String> {
    if !Path::new(SOCKET).exists() {
        return Ok(None);
    }
    send(Request::Snapshot)
}

#[cfg(not(all(feature = "gizlet-os", target_os = "linux")))]
pub fn snapshot() -> Result<Option<Job>, String> {
    Ok(None)
}

#[cfg(all(feature = "gizlet-os", target_os = "linux"))]
pub fn serve() -> Result<(), String> {
    use std::os::fd::FromRawFd;
    use std::os::unix::net::UnixListener;

    let pid = std::process::id().to_string();
    if std::env::var("LISTEN_PID").as_deref() != Ok(pid.as_str()) || std::env::var("LISTEN_FDS").as_deref() != Ok("1") {
        return Err("the update worker must be socket-activated by systemd".into());
    }
    if unsafe { libc::fcntl(3, libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
        return Err(io::Error::last_os_error().to_string());
    }
    let listener = unsafe { UnixListener::from_raw_fd(3) };
    let worker = Worker::default();
    for stream in listener.incoming() {
        let stream = stream.map_err(super::error)?;
        if let Err(error) = worker.receive(stream) {
            eprintln!("Gizlet OTA: {error}");
        }
    }
    Ok(())
}

#[cfg(all(feature = "gizlet-os", target_os = "linux"))]
#[derive(Clone, Default)]
struct Worker {
    job: std::sync::Arc<std::sync::Mutex<Option<Job>>>,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

#[cfg(all(feature = "gizlet-os", target_os = "linux"))]
impl Worker {
    fn receive(&self, mut stream: UnixStream) -> io::Result<()> {
        deadlines(&stream)?;
        let request = serde_json::from_reader(io::BufReader::new(&stream))?;
        match request {
            Request::Start { tag, host, mirror } => write(&mut stream, &self.start(tag, host, mirror)),
            Request::Cancel => write(&mut stream, &self.cancel()),
            Request::Snapshot => write(&mut stream, &*self.job.lock().unwrap()),
        }
    }

    fn start(&self, tag: String, host: String, mirror: Option<String>) -> Result<Job, super::Error> {
        let mut slot = self.job.lock().unwrap();
        if slot.as_ref().is_some_and(|job| matches!(job.state, State::Working { .. })) {
            return Err(super::Error::Busy { detail: "An update is already in progress".into() });
        }
        if super::pointer("pending").is_some() {
            return Err(super::Error::Busy { detail: "Restart to finish the pending update".into() });
        }
        if !super::valid_tag(&tag) || super::origin_for_target_with_override(&host, mirror.as_deref()).is_err() {
            return Err(super::Error::Other("Invalid update release or mirror".into()));
        }
        self.cancel.store(false, std::sync::atomic::Ordering::Release);
        let job = Job { tag, host, state: State::Working { phase: Progress::Runtime(0), cancelling: false } };
        *slot = Some(job.clone());
        let worker = self.clone();
        let input = job.clone();
        std::thread::spawn(move || worker.run(&input, mirror));
        Ok(job)
    }

    fn cancel(&self) -> bool {
        let mut slot = self.job.lock().unwrap();
        let Some(Job { state: State::Working { phase: Progress::System(_) | Progress::Runtime(_) | Progress::Launcher(_), cancelling }, .. }) = slot.as_mut()
            else { return false };
        self.cancel.store(true, std::sync::atomic::Ordering::Release);
        *cancelling = true;
        true
    }

    fn run(&self, input: &Job, mirror: Option<String>) {
        use std::sync::atomic::Ordering;

        let stage = || -> Result<(), super::Error> {
            let current = super::installed();
            let origin = super::origin_for_target_with_override(&input.host, mirror.as_deref())?;
            let allow_http = origin.starts_with("http://");
            let work = super::Temp::new(Path::new("/tmp/gizlet-ota.XXXXXX"))?;
            let offer = match super::read_offer_with_http(&current, &origin, &input.tag, &work, true, allow_http, super::channel())? {
                super::CheckOutcome::Available(offer) => offer,
                super::CheckOutcome::NeedsReflash { tag, required_protocol } => {
                    return Err(super::Error::NeedsReflash { tag, required_protocol });
                }
                super::CheckOutcome::Current => return Err(super::Error::Other("That release is no longer an update".into())),
            };
            super::install(&offer, &self.cancel, |progress| {
                let mut slot = self.job.lock().unwrap();
                if let Some(Job { state: State::Working { phase, cancelling: false }, .. }) = slot.as_mut() {
                    *phase = progress;
                }
            })
        };
        let result = stage();
        let mut slot = self.job.lock().unwrap();
        let state = match result {
            _ if self.cancel.load(Ordering::Acquire) => State::Cancelled,
            Ok(()) => State::Staged,
            Err(super::Error::Cancelled) => State::Cancelled,
            Err(error) => {
                eprintln!("Gizlet OTA: {error}");
                State::Failed(error)
            }
        };
        if let Some(job) = slot.as_mut() {
            job.state = state;
        }
    }
}
