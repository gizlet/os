//! On-demand background asset scan service (`gizlet-asset-scan`).
//!
//! On Gizlet OS (`feature = "gizlet-os"` on Linux), manual TF2 / external storage scans
//! run inside a socket-activated transient systemd unit (`systemd-run --unit=gizlet-asset-scan`)
//! with `Nice=10` and `IOSchedulingClass=idle` so launching a game or closing the Launcher
//! never interrupts an active scan, and switching back to Settings reconnects to live progress.
//! When no scan is running and idle for [`IDLE_EXIT_SECS`], the worker exits cleanly so systemd
//! removes the socket and reclaims all memory.
//!
//! On non-Gizlet-OS platforms (macOS / dev builds / unit tests), the exact same [`Worker`]
//! state machine runs in-process on a background thread.

pub use super::{ScanMode, ScanPhase};
use super::{
    load_rules, scan_roots_with_synced_rules, sync_local_rules, MountedVolumes, ScanRunError,
    ScanSummary, UsbMount,
};
use crate::apps::Library;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
#[cfg(any(all(feature = "gizlet-os", target_os = "linux"), test))]
use std::time::Duration;
use std::time::Instant;

#[cfg(any(all(feature = "gizlet-os", target_os = "linux"), test))]
use serde::de::DeserializeOwned;
#[cfg(any(all(feature = "gizlet-os", target_os = "linux"), test))]
use std::io::{self, Write};
#[cfg(any(all(feature = "gizlet-os", target_os = "linux"), test))]
use std::net::Shutdown;
#[cfg(any(all(feature = "gizlet-os", target_os = "linux"), test))]
use std::os::unix::net::UnixStream;

/// Live state of a background asset scan job.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ScanJobState {
    Running {
        phase: ScanPhase,
        current_dir: String,
        dirs_visited: usize,
        files_visited: usize,
        #[serde(default)]
        files_checked: usize,
        #[serde(default)]
        files_total: usize,
        zips_inspected: usize,
        matches_found: usize,
        cancelling: bool,
    },
    Completed(ScanSummary),
    Cancelled,
    Failed { message: String },
}

/// Snapshot of the latest (or active) background scan job.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanJob {
    pub id: u64,
    #[serde(default)]
    pub mode: ScanMode,
    pub roots: Vec<String>,
    pub state: ScanJobState,
}

impl ScanJob {
    pub fn is_running(&self) -> bool {
        matches!(self.state, ScanJobState::Running { .. })
    }

    pub fn is_cancelling(&self) -> bool {
        matches!(self.state, ScanJobState::Running { cancelling: true, .. })
    }
}

#[cfg(any(all(feature = "gizlet-os", target_os = "linux"), test))]
#[derive(Debug, Deserialize, Serialize)]
enum Request {
    Start {
        #[serde(default)]
        roots: Vec<PathBuf>,
        #[serde(default)]
        mode: ScanMode,
        /// Snapshot captured before socket activation, so a replacement drive
        /// cannot inherit a previous drive's scan request.
        #[serde(default)]
        usb: Vec<UsbMount>,
        /// Retained only for wire compatibility with older launchers; scans are always offline.
        #[serde(default, skip_serializing)]
        offline: bool,
    },
    Cancel,
    Snapshot,
}

#[cfg(any(all(feature = "gizlet-os", target_os = "linux"), test))]
fn write_msg(stream: &mut UnixStream, value: &impl Serialize) -> io::Result<()> {
    stream.write_all(&serde_json::to_vec(value)?)?;
    stream.shutdown(Shutdown::Write)
}

#[cfg(any(all(feature = "gizlet-os", target_os = "linux"), test))]
fn deadlines(stream: &UnixStream) -> io::Result<()> {
    let timeout = Some(Duration::from_millis(1500));
    stream.set_read_timeout(timeout)?;
    stream.set_write_timeout(timeout)
}

#[cfg(any(all(feature = "gizlet-os", target_os = "linux"), test))]
fn exchange<Response: DeserializeOwned>(
    mut stream: UnixStream,
    request: &Request,
) -> io::Result<Response> {
    deadlines(&stream)?;
    write_msg(&mut stream, request)?;
    Ok(serde_json::from_reader(io::BufReader::new(stream))?)
}

/// Shared worker state machine used both by the systemd socket-activated worker
/// and by the in-process fallback / unit tests.
#[derive(Clone)]
pub(crate) struct Worker {
    prefix: PathBuf,
    state_file: Option<PathBuf>,
    active_file: Option<PathBuf>,
    job: Arc<Mutex<Option<ScanJob>>>,
    cancel: Arc<AtomicBool>,
    next_id: Arc<AtomicU64>,
    last_activity: Arc<Mutex<Instant>>,
}

impl Worker {
    pub(crate) fn new(prefix: PathBuf) -> Self {
        Self::with_runtime_files(prefix, None, None)
    }

    pub(crate) fn with_runtime_files(
        prefix: PathBuf,
        state_file: Option<PathBuf>,
        active_file: Option<PathBuf>,
    ) -> Self {
        // Recover previous job id from state file (if worker restarted after idle exit)
        // so consecutive job IDs stay strictly monotonic across restarts.
        let prev_job: Option<ScanJob> = state_file
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| serde_json::from_str(&s).ok());
        let next_id = prev_job.as_ref().map_or(1, |j| j.id.saturating_add(1));
        Self {
            prefix,
            state_file,
            active_file,
            job: Arc::new(Mutex::new(prev_job)),
            cancel: Arc::new(AtomicBool::new(false)),
            next_id: Arc::new(AtomicU64::new(next_id)),
            last_activity: Arc::new(Mutex::new(Instant::now())),
        }
    }

    fn touch(&self) {
        if let Ok(mut guard) = self.last_activity.lock() {
            *guard = Instant::now();
        }
    }

    pub(crate) fn snapshot(&self) -> Option<ScanJob> {
        self.touch();
        self.job.lock().ok().and_then(|g| g.clone())
    }

    #[cfg(all(feature = "gizlet-os", target_os = "linux"))]
    pub(crate) fn is_running(&self) -> bool {
        self.job
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(ScanJob::is_running))
            .unwrap_or(false)
    }

    #[cfg(all(feature = "gizlet-os", target_os = "linux"))]
    pub(crate) fn idle_elapsed(&self) -> Duration {
        self.last_activity
            .lock()
            .map(|t| t.elapsed())
            .unwrap_or_default()
    }

    pub(crate) fn start(
        &self,
        roots: Vec<PathBuf>,
        mode: ScanMode,
        usb: Vec<UsbMount>,
    ) -> Result<ScanJob, String> {
        self.touch();
        let mounted = MountedVolumes::detect();
        mounted.check_usb(&usb).map_err(|e| e.to_string())?;
        let resolved_roots = if roots.is_empty() {
            if mode == ScanMode::Rematch {
                mounted.rematchable_roots_for_prefix(&self.prefix)
            } else {
                mounted.default_scan_roots_for_prefix(&self.prefix)
            }
        } else {
            roots
        };
        if resolved_roots.is_empty() {
            let msg = if mode == ScanMode::Rematch {
                "no cached file index found for mounted storage; run a scan first"
            } else {
                "no storage roots available to scan"
            };
            return Err(msg.into());
        }

        let mut slot = self.job.lock().map_err(|_| "scan worker state poisoned".to_string())?;
        if slot.as_ref().is_some_and(ScanJob::is_running) {
            return Err("a scan is already in progress".into());
        }
        self.cancel.store(false, Ordering::Release);
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let root_labels: Vec<String> = resolved_roots
            .iter()
            .map(|r| r.to_string_lossy().into_owned())
            .collect();
        let initial_phase = if mode == ScanMode::Rematch {
            ScanPhase::Matching
        } else {
            ScanPhase::IndexingFiles
        };
        let initial = ScanJob {
            id,
            mode,
            roots: root_labels,
            state: ScanJobState::Running {
                phase: initial_phase,
                current_dir: String::new(),
                dirs_visited: 0,
                files_visited: 0,
                files_checked: 0,
                files_total: 0,
                zips_inspected: 0,
                matches_found: 0,
                cancelling: false,
            },
        };
        // Persist the active marker while holding `self.job` lock so it is strictly
        // serialized with the previous job's `finish()` state persistence and marker cleanup.
        if let Some(active) = &self.active_file {
            let _ = std::fs::write(active, format!("{id}\n"));
        }
        *slot = Some(initial.clone());
        drop(slot);

        let worker = self.clone();
        std::thread::spawn(move || worker.run(id, resolved_roots, mounted, mode));
        Ok(initial)
    }

    pub(crate) fn cancel(&self) -> bool {
        self.touch();
        let Ok(mut slot) = self.job.lock() else { return false };
        let Some(ScanJob {
            state: ScanJobState::Running { cancelling, .. },
            ..
        }) = slot.as_mut()
        else {
            return false;
        };
        self.cancel.store(true, Ordering::Release);
        *cancelling = true;
        true
    }

    fn run(
        &self,
        job_id: u64,
        roots: Vec<PathBuf>,
        mounted: MountedVolumes,
        mode: ScanMode,
    ) {
        struct PanicCleanup {
            worker: Worker,
            job_id: u64,
        }
        impl Drop for PanicCleanup {
            fn drop(&mut self) {
                // Only finalize & remove `.active` if `run` unwound before calling `finish`,
                // and strictly while this `job_id` is still the active job under `self.job` lock.
                if let Ok(mut slot) = self.worker.job.lock() {
                    if let Some(job) = slot.as_mut().filter(|j| j.id == self.job_id && j.is_running()) {
                        job.state = ScanJobState::Failed {
                            message: "scan worker interrupted unexpectedly".into(),
                        };
                        self.worker.persist_and_clear_active_locked(job);
                    }
                }
            }
        }
        let _guard = PanicCleanup {
            worker: self.clone(),
            job_id,
        };

        let library = Library::new(self.prefix.clone());
        let rules = sync_local_rules(&library).unwrap_or_else(|_| load_rules(&self.prefix));

        if self.cancel.load(Ordering::Acquire) {
            self.finish(job_id, ScanJobState::Cancelled);
            return;
        }
        self.touch();

        let result = scan_roots_with_synced_rules(
            &library,
            &rules,
            &roots,
            &mounted,
            mode,
            &self.cancel,
            &mut |p| {
                self.touch();
                if let Ok(mut slot) = self.job.lock() {
                    if let Some(job) = slot.as_mut().filter(|j| j.id == job_id) {
                        if let ScanJobState::Running {
                            phase,
                            current_dir,
                            dirs_visited,
                            files_visited,
                            files_checked,
                            files_total,
                            zips_inspected,
                            matches_found,
                            ..
                        } = &mut job.state
                        {
                            *phase = p.phase;
                            current_dir.clone_from(&p.current_dir);
                            *dirs_visited = p.dirs_visited;
                            *files_visited = p.files_visited;
                            *files_checked = p.files_checked;
                            *files_total = p.files_total;
                            *zips_inspected = p.zips_inspected;
                            *matches_found = p.matches_found;
                        }
                    }
                }
            },
        );

        let final_state = match result {
            Ok(summary) => ScanJobState::Completed(summary),
            Err(ScanRunError::Cancelled) => ScanJobState::Cancelled,
            Err(ScanRunError::Message(message)) => {
                if self.cancel.load(Ordering::Acquire) {
                    ScanJobState::Cancelled
                } else {
                    ScanJobState::Failed { message }
                }
            }
        };
        self.finish(job_id, final_state);
    }

    /// Persists finalized job state and clears `.active` while the caller holds `self.job` lock.
    fn persist_and_clear_active_locked(&self, job: &ScanJob) {
        if let Some(path) = &self.state_file {
            if let Ok(bytes) = serde_json::to_vec(job) {
                let tmp = path.with_extension("state.tmp");
                if std::fs::write(&tmp, &bytes).is_ok() {
                    let _ = std::fs::rename(&tmp, path);
                }
            }
        }
        if let Some(active) = &self.active_file {
            let _ = std::fs::remove_file(active);
        }
    }

    fn finish(&self, job_id: u64, state: ScanJobState) {
        self.touch();
        if let Ok(mut slot) = self.job.lock() {
            if let Some(job) = slot.as_mut().filter(|j| j.id == job_id) {
                job.state = state;
                let finalized = job.clone();
                self.persist_and_clear_active_locked(&finalized);
            }
        }
    }

    #[cfg(any(all(feature = "gizlet-os", target_os = "linux"), test))]
    fn receive(&self, mut stream: UnixStream) -> io::Result<()> {
        deadlines(&stream)?;
        let request: Request = serde_json::from_reader(io::BufReader::new(&stream))?;
        match request {
            Request::Start { roots, mode, usb, offline: _ } => {
                write_msg(&mut stream, &self.start(roots, mode, usb))
            }
            Request::Cancel => write_msg(&mut stream, &self.cancel()),
            Request::Snapshot => write_msg(&mut stream, &self.snapshot()),
        }
    }
}

#[cfg(all(feature = "gizlet-os", target_os = "linux"))]
mod systemd {
    use super::*;
    use crate::store::sha256_hex;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::net::UnixListener;

    /// Idle seconds after the last request / scan completion before the worker exits cleanly.
    const IDLE_EXIT_SECS: u64 = 60;

    fn unit_and_paths(prefix: &Path) -> (String, PathBuf, PathBuf, PathBuf) {
        let mirror = gizlet_base::sites::env_override();
        let unit = if gizlet_base::paths::is_system_data_root(prefix) && mirror.is_none() {
            "gizlet-asset-scan".to_string()
        } else {
            let mut key = prefix.as_os_str().as_encoded_bytes().to_vec();
            if let Some(origin) = mirror {
                key.push(0);
                key.extend_from_slice(origin.as_bytes());
            }
            format!("gizlet-asset-scan-{}", sha256_hex(&key))
        };
        let socket = PathBuf::from(format!("/run/{unit}.sock"));
        let state = PathBuf::from(format!("/run/{unit}.state"));
        let active = PathBuf::from(format!("/run/{unit}.active"));
        (unit, socket, state, active)
    }

    fn read_saved_state(state_file: &Path) -> Option<ScanJob> {
        let text = std::fs::read_to_string(state_file).ok()?;
        serde_json::from_str(&text).ok()
    }

    fn send<Response: DeserializeOwned>(socket: &Path, request: &Request) -> Result<Response, String> {
        UnixStream::connect(socket)
            .and_then(|stream| exchange(stream, request))
            .map_err(|error| format!("Asset scan service: {error}"))
    }

    fn ensure_started(prefix: &Path, unit: &str, socket: &Path) -> Result<(), String> {
        let mut reset = std::process::Command::new("/usr/bin/systemctl");
        let _ = gizlet_base::process::isolate_child(reset.args([
            "reset-failed",
            &format!("{unit}.service"),
            &format!("{unit}.socket"),
        ]))
        .output();

        let mut cmd = std::process::Command::new("/usr/bin/systemd-run");
        cmd.args([
            "--quiet",
            "--service-type=exec",
            "--property=Nice=10",
            "--property=IOSchedulingClass=idle",
            "--socket-property=SocketMode=0600",
            "--socket-property=RemoveOnStop=yes",
            "--expand-environment=no",
        ]);
        cmd.arg(format!("--unit={unit}"));
        cmd.arg(format!("--socket-property=ListenStream={}", socket.display()));
        let mut env_prefix = std::ffi::OsString::from("--setenv=GIZLET_PREFIX=");
        env_prefix.push(prefix);
        cmd.arg(env_prefix);
        if let Some(mirror) = std::env::var_os(gizlet_base::sites::MIRROR_ENV) {
            let mut assignment = std::ffi::OsString::from("--setenv=GIZLET_MIRROR=");
            assignment.push(mirror);
            cmd.arg(assignment);
        }
        let output = gizlet_base::process::isolate_child(cmd.args(["/usr/bin/gizlet", "assets-worker"]))
            .output()
            .map_err(|error| format!("cannot start asset scan service: {error}"))?;
        if !output.status.success() && !socket.exists() {
            return Err(format!(
                "cannot start asset scan service: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(())
    }

    pub fn start_for_mounts(
        prefix: &Path,
        roots: Vec<PathBuf>,
        mode: ScanMode,
        usb: Vec<UsbMount>,
    ) -> Result<ScanJob, String> {
        let (unit, socket, _, _) = unit_and_paths(prefix);
        let req = Request::Start { roots, mode, usb, offline: true };
        if socket.exists() {
            match UnixStream::connect(&socket).and_then(|s| exchange::<Result<ScanJob, String>>(s, &req)) {
                Ok(resp) => return resp,
                Err(err)
                    if matches!(
                        err.kind(),
                        io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound
                    ) => {}
                Err(err) => return Err(format!("Asset scan service: {err}")),
            }
        }
        ensure_started(prefix, &unit, &socket)?;
        send::<Result<ScanJob, String>>(&socket, &req)?
    }

    pub fn cancel(prefix: &Path) -> Result<bool, String> {
        let (_, socket, _, active) = unit_and_paths(prefix);
        if !socket.exists() || !active.exists() {
            return Ok(false);
        }
        match UnixStream::connect(&socket).and_then(|s| exchange::<bool>(s, &Request::Cancel)) {
            Ok(v) => Ok(v),
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound
                ) =>
            {
                Ok(false)
            }
            Err(err) => Err(format!("Asset scan service: {err}")),
        }
    }

    pub fn snapshot(prefix: &Path) -> Result<Option<ScanJob>, String> {
        let (_, socket, state_file, active) = unit_and_paths(prefix);
        if !active.exists() {
            return Ok(read_saved_state(&state_file));
        }
        if !socket.exists() {
            return Ok(read_saved_state(&state_file));
        }
        match UnixStream::connect(&socket).and_then(|s| exchange::<Option<ScanJob>>(s, &Request::Snapshot)) {
            Ok(Some(job)) => Ok(Some(job)),
            Ok(None) => Ok(read_saved_state(&state_file)),
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound
                ) =>
            {
                Ok(read_saved_state(&state_file))
            }
            Err(err) => Err(format!("Asset scan service: {err}")),
        }
    }

    pub fn serve() -> Result<(), String> {
        let pid = std::process::id().to_string();
        if std::env::var("LISTEN_PID").as_deref() != Ok(pid.as_str())
            || std::env::var("LISTEN_FDS").as_deref() != Ok("1")
        {
            return Err("the asset scan worker must be socket-activated by systemd".into());
        }
        if unsafe { libc::fcntl(3, libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
            return Err(io::Error::last_os_error().to_string());
        }
        let listener = unsafe { UnixListener::from_raw_fd(3) };
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("failed to configure listener: {e}"))?;
        let prefix = gizlet_base::paths::prefix();
        let (_, _, state_file, active_file) = unit_and_paths(&prefix);
        // Clear any stale `.active` left by a hard kill before this worker started.
        let _ = std::fs::remove_file(&active_file);
        let worker = Worker::with_runtime_files(prefix, Some(state_file), Some(active_file));
        let fd = listener.as_raw_fd();

        loop {
            let mut pfd = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let rc = unsafe { libc::poll(&mut pfd, 1, 2000) };
            if rc < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(format!("poll failed: {err}"));
            }
            if rc == 0 {
                if !worker.is_running() && worker.idle_elapsed() >= Duration::from_secs(IDLE_EXIT_SECS) {
                    return Ok(());
                }
                continue;
            }
            match listener.accept() {
                Ok((stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    if let Err(error) = worker.receive(stream) {
                        eprintln!("gizlet assets-worker: {error}");
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => continue,
                Err(err) => return Err(format!("accept failed: {err}")),
            }
        }
    }
}

#[cfg(not(all(feature = "gizlet-os", target_os = "linux")))]
mod local {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::OnceLock;

    fn registry() -> &'static Mutex<BTreeMap<PathBuf, Worker>> {
        static REGISTRY: OnceLock<Mutex<BTreeMap<PathBuf, Worker>>> = OnceLock::new();
        REGISTRY.get_or_init(|| Mutex::new(BTreeMap::new()))
    }

    fn worker_for(prefix: &Path) -> Worker {
        let mut map = registry().lock().unwrap_or_else(|e| e.into_inner());
        map.entry(prefix.to_path_buf())
            .or_insert_with(|| Worker::new(prefix.to_path_buf()))
            .clone()
    }

    pub fn start_for_mounts(
        prefix: &Path,
        roots: Vec<PathBuf>,
        mode: ScanMode,
        usb: Vec<UsbMount>,
    ) -> Result<ScanJob, String> {
        worker_for(prefix).start(roots, mode, usb)
    }

    pub fn cancel(prefix: &Path) -> Result<bool, String> {
        Ok(worker_for(prefix).cancel())
    }

    pub fn snapshot(prefix: &Path) -> Result<Option<ScanJob>, String> {
        Ok(worker_for(prefix).snapshot())
    }
}

#[cfg(all(feature = "gizlet-os", target_os = "linux"))]
pub use systemd::{cancel, serve, snapshot, start_for_mounts};

#[cfg(not(all(feature = "gizlet-os", target_os = "linux")))]
pub use local::{cancel, snapshot, start_for_mounts};

pub fn start(prefix: &Path, roots: Vec<PathBuf>) -> Result<ScanJob, String> {
    start_with_mode(prefix, roots, ScanMode::Fast)
}

pub fn start_with_mode(prefix: &Path, roots: Vec<PathBuf>, mode: ScanMode) -> Result<ScanJob, String> {
    let usb = MountedVolumes::detect().usb_for_roots(&roots);
    start_for_mounts(prefix, roots, mode, usb)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::AtomicU64;

    struct TestDir(PathBuf);
    impl TestDir {
        fn new(label: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(1);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "gizlet-asset-jobs-{label}-{}-{n}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn worker_runs_reports_progress_and_completes_independent_of_systemd() {
        let td = TestDir::new("complete");
        let prefix = td.path().join("prefix");
        let storage = td.path().join("tf2");
        let state_file = td.path().join("scan.state");
        let active_file = td.path().join("scan.active");
        fs::create_dir_all(storage.join("Roms/GB")).unwrap();
        let mut rom = vec![0u8; 32_768];
        rom[308..314].copy_from_slice(b"TETRIS");
        fs::write(storage.join("Roms/GB/Tetris.gb"), &rom).unwrap();

        let worker = Worker::with_runtime_files(
            prefix,
            Some(state_file.clone()),
            Some(active_file.clone()),
        );
        let job = worker.start(vec![storage], ScanMode::Fast, Vec::new()).unwrap();
        assert!(job.is_running());

        let deadline = Instant::now() + Duration::from_secs(10);
        let final_job = loop {
            let snap = worker.snapshot().expect("snapshot present");
            if !snap.is_running() {
                break snap;
            }
            assert!(Instant::now() < deadline, "scan job timed out");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(final_job.id, job.id);
        assert!(!active_file.exists(), "active marker removed on finish");
        let persisted: ScanJob =
            serde_json::from_str(&fs::read_to_string(&state_file).unwrap()).unwrap();
        assert_eq!(persisted, final_job);
        match final_job.state {
            ScanJobState::Completed(summary) => {
                assert_eq!(summary.volumes_updated, 1);
                assert!(summary.files_visited >= 1);
            }
            other => panic!("expected Completed, got {other:?}"),
        }
    }

    #[test]
    fn scan_job_state_variants_round_trip_json_including_failed() {
        let cases = vec![
            ScanJob {
                id: 1,
                mode: ScanMode::Fast,
                roots: vec!["/media/tf2".into()],
                state: ScanJobState::Running {
                    phase: ScanPhase::IndexingFiles,
                    current_dir: "Roms/GBA".into(),
                    dirs_visited: 4,
                    files_visited: 42,
                    files_checked: 0,
                    files_total: 0,
                    zips_inspected: 0,
                    matches_found: 0,
                    cancelling: false,
                },
            },
            ScanJob {
                id: 2,
                mode: ScanMode::Fast,
                roots: vec!["/media/tf2".into()],
                state: ScanJobState::Completed(ScanSummary {
                    scanned_roots: vec!["/media/tf2".into()],
                    volumes_updated: 1,
                    matches_found: 3,
                    matched_games: 2,
                    ..ScanSummary::default()
                }),
            },
            ScanJob {
                id: 3,
                mode: ScanMode::Deep,
                roots: vec!["/media/tf2".into()],
                state: ScanJobState::Cancelled,
            },
            ScanJob {
                id: 4,
                mode: ScanMode::Rematch,
                roots: vec!["/media/tf2".into()],
                state: ScanJobState::Failed {
                    message: "/media/tf2: No such file or directory".into(),
                },
            },
        ];
        for job in cases {
            let json = serde_json::to_string(&job).expect("ScanJob must serialize cleanly");
            let decoded: ScanJob =
                serde_json::from_str(&json).expect("ScanJob must deserialize cleanly");
            assert_eq!(decoded, job);
        }
    }

    #[cfg(unix)]
    #[test]
    fn unix_socket_protocol_round_trips_start_snapshot_and_cancel() {
        use std::os::unix::net::UnixListener;

        let td = TestDir::new("socket");
        let prefix = td.path().join("prefix");
        let storage = td.path().join("tf2");
        fs::create_dir_all(&storage).unwrap();
        fs::write(storage.join("dummy.txt"), b"hello").unwrap();

        let sock_path = td.path().join("scan.sock");
        let listener = UnixListener::bind(&sock_path).unwrap();
        let worker = Worker::new(prefix);
        let server_worker = worker.clone();
        let server = std::thread::spawn(move || {
            for stream in listener.incoming().take(3) {
                server_worker.receive(stream.unwrap()).unwrap();
            }
        });

        let started: Result<ScanJob, String> = exchange(
            UnixStream::connect(&sock_path).unwrap(),
            &Request::Start { roots: vec![storage], mode: ScanMode::Fast, usb: Vec::new(), offline: true },
        )
        .unwrap();
        let started = started.unwrap();
        assert_eq!(started.id, 1);

        let snap: Option<ScanJob> = exchange(
            UnixStream::connect(&sock_path).unwrap(),
            &Request::Snapshot,
        )
        .unwrap();
        assert!(snap.is_some());

        let _cancelled: bool = exchange(
            UnixStream::connect(&sock_path).unwrap(),
            &Request::Cancel,
        )
        .unwrap();

        server.join().unwrap();
    }
}
