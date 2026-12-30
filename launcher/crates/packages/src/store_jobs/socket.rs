use super::{Queue, Request, Snapshot};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::io::{self, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::time::Duration;

#[derive(Deserialize, Serialize)]
enum Command {
    Submit(Vec<Request>),
    Cancel(String),
    Snapshot,
}

const WRITE_TIMEOUT: Duration = Duration::from_secs(2);
const IPC_READ_TIMEOUT: Duration = Duration::from_secs(2);
const SUBMIT_READ_TIMEOUT: Duration = Duration::from_secs(10);
const RECEIVE_TIMEOUT: Duration = Duration::from_secs(3);

fn write_message(stream: &mut UnixStream, message: &impl Serialize) -> io::Result<()> {
    stream.write_all(&serde_json::to_vec(message)?)?;
    stream.shutdown(Shutdown::Write)
}

fn read_timeout(command: &Command) -> Duration {
    match command {
        // Cold-starting the socket-activated worker from SquashFS under Nice=10
        // and IOSchedulingClass=idle can take several seconds before it reads
        // the first Submit command.
        Command::Submit(_) => SUBMIT_READ_TIMEOUT,
        Command::Cancel(_) | Command::Snapshot => IPC_READ_TIMEOUT,
    }
}

fn exchange<Response: DeserializeOwned>(mut stream: UnixStream, command: Command) -> io::Result<Response> {
    stream.set_read_timeout(Some(read_timeout(&command)))?;
    stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
    write_message(&mut stream, &command)?;
    Ok(serde_json::from_reader(io::BufReader::new(stream))?)
}

fn receive(queue: &Queue, mut stream: UnixStream) -> io::Result<()> {
    stream.set_read_timeout(Some(RECEIVE_TIMEOUT))?;
    stream.set_write_timeout(Some(RECEIVE_TIMEOUT))?;
    let command = serde_json::from_reader(io::BufReader::new(&stream))?;
    match command {
        Command::Submit(requests) => write_message(&mut stream, &queue.submit(requests)),
        Command::Cancel(id) => {
            queue.cancel(&id);
            write_message(&mut stream, &())
        }
        Command::Snapshot => write_message(&mut stream, &queue.snapshot()),
    }
}

#[cfg(all(feature = "gizlet-os", target_os = "linux"))]
mod systemd {
    use super::*;
    use crate::apps;
    use crate::store::{sha256_hex, Error};
    use crate::store_jobs::Job;
    use std::os::fd::FromRawFd;
    use std::os::unix::net::UnixListener;
    use std::path::PathBuf;
    use std::time::Instant;

    const CONNECT_RETRY_LIMIT: Duration = Duration::from_millis(500);
    const CONNECT_RETRY_STEP: Duration = Duration::from_millis(25);

    pub struct Remote {
        prefix: PathBuf,
        unit: String,
        socket: PathBuf,
    }

    impl Remote {
        pub fn new(library: &apps::Library) -> Self {
            let prefix = library.prefix().to_owned();
            let mirror = gizlet_base::sites::env_override();
            let unit = if gizlet_base::paths::is_system_data_root(&prefix) && mirror.is_none() {
                "gizlet-store-jobs".into()
            } else {
                let mut key = prefix.as_os_str().as_encoded_bytes().to_vec();
                if let Some(origin) = mirror {
                    key.push(0);
                    key.extend_from_slice(origin.as_bytes());
                }
                format!("gizlet-store-jobs-{}", sha256_hex(&key))
            };
            let socket = PathBuf::from(format!("/run/{unit}.sock"));
            Self { prefix, unit, socket }
        }

        fn connect(&self, retry: bool) -> io::Result<UnixStream> {
            let deadline = retry.then(|| Instant::now() + CONNECT_RETRY_LIMIT);
            loop {
                match UnixStream::connect(&self.socket) {
                    Ok(stream) => return Ok(stream),
                    Err(error)
                        if matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused)
                            && deadline.is_some_and(|limit| Instant::now() < limit) =>
                    {
                        std::thread::sleep(CONNECT_RETRY_STEP);
                    }
                    Err(error) => return Err(error),
                }
            }
        }

        fn send<Response: DeserializeOwned>(&self, command: Command, retry_connect: bool) -> Result<Response, Error> {
            self.connect(retry_connect)
                .and_then(|stream| exchange(stream, command))
                .map_err(|error| Error::Other(format!("Store service: {error}")))
        }

        pub fn submit(&self, requests: Vec<Request>) -> Result<Vec<Job>, Error> {
            let mut started = false;
            if !self.socket.exists() {
                let mut start = std::process::Command::new("/usr/bin/systemd-run");
                start.args([
                    "--quiet",
                    "--service-type=exec",
                    "--property=Nice=10",
                    "--property=IOSchedulingClass=idle",
                    "--socket-property=SocketMode=0600",
                    "--socket-property=RemoveOnStop=yes",
                    "--expand-environment=no",
                ]);
                start.arg(format!("--unit={}", self.unit));
                start.arg(format!("--socket-property=ListenStream={}", self.socket.display()));
                let mut prefix = std::ffi::OsString::from("--setenv=GIZLET_PREFIX=");
                prefix.push(&self.prefix);
                start.arg(prefix);
                if let Some(mirror) = std::env::var_os(gizlet_base::sites::MIRROR_ENV) {
                    let mut assignment = std::ffi::OsString::from("--setenv=GIZLET_MIRROR=");
                    assignment.push(mirror);
                    start.arg(assignment);
                }
                let output = gizlet_base::process::isolate_child(start.args(["/usr/bin/gizlet", "store", "worker"])).output()
                    .map_err(|error| Error::Other(format!("cannot start Store service: {error}")))?;
                if !output.status.success() && !self.socket.exists() {
                    return Err(Error::Other(format!("cannot start Store service: {}", String::from_utf8_lossy(&output.stderr).trim())));
                }
                started = true;
            }
            self.send(Command::Submit(requests), started)
        }

        pub fn cancel(&self, id: &str) -> Result<(), Error> {
            self.send(Command::Cancel(id.into()), false)
        }

        pub fn snapshot(&self) -> Result<Snapshot, Error> {
            if !self.socket.exists() {
                return Ok(Snapshot::default());
            }
            self.send(Command::Snapshot, false)
        }
    }

    pub fn serve() -> Result<(), String> {
        let pid = std::process::id().to_string();
        if std::env::var("LISTEN_PID").as_deref() != Ok(pid.as_str()) || std::env::var("LISTEN_FDS").as_deref() != Ok("1") {
            return Err("the Store worker must be socket-activated by systemd".into());
        }
        if unsafe { libc::fcntl(3, libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
            return Err(io::Error::last_os_error().to_string());
        }
        let listener = unsafe { UnixListener::from_raw_fd(3) };
        let queue = Queue::new(gizlet_base::paths::prefix(), None);
        loop {
            let (stream, _) = listener.accept().map_err(|error| error.to_string())?;
            if let Err(error) = receive(&queue, stream) {
                eprintln!("gizlet store worker: {error}");
            }
        }
    }
}

#[cfg(all(feature = "gizlet-os", target_os = "linux"))]
pub use systemd::{serve, Remote};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apps::{Kind, Library};
    use crate::store::{Error, Store};
    use crate::store_jobs::Operation;
    use std::fs::{self, File};
    use std::path::PathBuf;
    use std::time::{Instant, SystemTime};

    fn send<Response: DeserializeOwned>(queue: &Queue, command: Command) -> Response {
        let (client, server) = UnixStream::pair().unwrap();
        let queue = queue.clone();
        std::thread::spawn(move || receive(&queue, server).unwrap());
        exchange(client, command).unwrap()
    }

    #[test]
    fn jobs_outlive_the_client_and_reconnect_with_status_and_results() {
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_nanos();
        let prefix = std::env::temp_dir().join(format!("gizlet-store-jobs-{}-{now}", std::process::id()));
        let library = Library::new(prefix.clone());
        let lock_path: PathBuf = library.device_dir().join("store/.lock");
        fs::create_dir_all(lock_path.parent().unwrap()).unwrap();
        let lock = File::create(lock_path).unwrap();
        lock.lock().unwrap();
        let store = Store::with_api(&library, "http://127.0.0.1:9");
        let queue = Queue::new(prefix.clone(), Some(store));
        let install = || Request { repo: "github.com/test/active".into(), id: "dev.test.active".into(), name: "Active".into(), operation: Operation::Install(Kind::App), channel: None };
        let remove = Request { repo: "github.com/test/next".into(), id: "dev.test.next".into(), name: "Next".into(), operation: Operation::Remove, channel: None };
        let accepted: Vec<crate::store_jobs::Job> = send(&queue, Command::Submit(vec![remove, install(), install()]));
        assert_eq!(accepted.iter().map(|job| job.id.as_str()).collect::<Vec<_>>(), ["dev.test.next", "dev.test.active"]);
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let snapshot: Snapshot = send(&queue, Command::Snapshot);
            if let Some(active) = snapshot.active {
                assert_eq!(active.id, "dev.test.next");
                assert_eq!(snapshot.waiting[0].id, "dev.test.active");
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        send::<()>(&queue, Command::Cancel("dev.test.active".into()));
        let snapshot: Snapshot = send(&queue, Command::Snapshot);
        assert!(snapshot.waiting.is_empty());
        assert_eq!(snapshot.finished[0].result, Err(Error::Cancelled));
        drop(lock);
        let mut finished = Vec::new();
        while finished.is_empty() && Instant::now() < deadline {
            finished.extend(send::<Snapshot>(&queue, Command::Snapshot).finished);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(finished.len(), 1);
        assert_eq!(finished[0].job.id, "dev.test.next");
        assert!(matches!(finished[0].result, Err(Error::Other(_))));
        fs::remove_dir_all(prefix).unwrap();
    }

    #[test]
    fn submit_tolerates_cold_start_delay_beyond_old_750ms_timeout() {
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_nanos();
        let prefix = std::env::temp_dir().join(format!("gizlet-store-jobs-cold-{}-{now}", std::process::id()));
        let library = Library::new(prefix.clone());
        let lock_path: PathBuf = library.device_dir().join("store/.lock");
        fs::create_dir_all(lock_path.parent().unwrap()).unwrap();
        let lock = File::create(lock_path).unwrap();
        lock.lock().unwrap();
        let store = Store::with_api(&library, "http://127.0.0.1:9");
        let queue = Queue::new(prefix.clone(), Some(store));
        let (client, server) = UnixStream::pair().unwrap();
        let server_queue = queue.clone();
        let worker = std::thread::spawn(move || {
            // Simulate cold-loading /usr/bin/gizlet from SquashFS under Nice=10 + idle IO.
            std::thread::sleep(Duration::from_millis(900));
            receive(&server_queue, server).unwrap();
        });
        let req = Request {
            repo: "github.com/test/cold".into(),
            id: "dev.test.cold".into(),
            name: "Cold".into(),
            operation: Operation::Install(Kind::App),
            channel: None,
        };
        let accepted: Vec<crate::store_jobs::Job> = exchange(client, Command::Submit(vec![req])).unwrap();
        worker.join().unwrap();
        assert_eq!(accepted.len(), 1);
        assert_eq!(accepted[0].id, "dev.test.cold");
        queue.cancel("dev.test.cold");
        drop(lock);
        let deadline = Instant::now() + Duration::from_secs(3);
        while queue.snapshot().finished.is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = fs::remove_dir_all(prefix);
    }
}
