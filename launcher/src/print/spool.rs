//! The print queue, in `<prefix>/device/print`: the printers added, shared by
//! every profile like Wi-Fi networks, and the jobs, each a JSON file beside
//! its document. A worker, `gizlet print worker`, sends the jobs one at a time
//! and follows them on the printer. It starts with the first job and stops
//! once the queue has been empty for a while; on Gizlet OS systemd runs it, so
//! printing goes on while the launcher hands the screen to an app.
//!
//! ```text
//! printers.json          the printers added, with what each said it supports
//! jobs/<id>.json         a job: its printer, options, state and progress
//! jobs/<id>.pdf          its document, kept until it is printed
//! jobs/<id>.send         the request being sent: IPP header and document
//! jobs/<id>.cancel       asks the worker to stop the job
//! .lock, .worker         held while the queue changes, and while a worker runs
//! ```

use super::device::{self, Device};
use super::ipp::{self, Message, GROUP_JOB, GROUP_OPERATION};
use super::pdfium::Document;
use super::render::{self, Output, Settings};
use super::transport;
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Finished jobs kept for the queue's history.
const HISTORY: usize = 20;
/// How long a worker waits with nothing to do before it stops.
const IDLE: Duration = Duration::from_secs(20);
/// How often a job whose printer does not answer is tried again, and for how long.
const RETRY: i64 = 15;
const GIVE_UP: i64 = 3600;
/// How long a printer may keep a job unfinished before the worker stops following it.
const FOLLOW_LIMIT: Duration = Duration::from_secs(24 * 3600);
/// How often the printer is asked about a job it has.
const FOLLOW: Duration = Duration::from_secs(2);
/// The largest document accepted.
pub const MAX_DOCUMENT: usize = 64 << 20;

/// A printer added on this device.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Printer {
    /// Its name on the device, unique: what apps and settings call it.
    pub name: String,
    /// Its address: `ipp://` or `ipps://`.
    pub uri: String,
    pub device: Device,
    pub added: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JobState {
    /// Waiting its turn, or for its printer to answer.
    Pending,
    /// Being prepared, sent or printed.
    Processing,
    Completed,
    Canceled,
    Aborted,
}

impl JobState {
    pub fn finished(self) -> bool {
        matches!(self, JobState::Completed | JobState::Canceled | JobState::Aborted)
    }

    pub fn word(self) -> &'static str {
        match self {
            JobState::Pending => "pending",
            JobState::Processing => "processing",
            JobState::Completed => "completed",
            JobState::Canceled => "canceled",
            JobState::Aborted => "aborted",
        }
    }
}

/// What a job asks of the printer. Unset options take the printer's defaults.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct JobOptions {
    pub title: String,
    pub copies: u32,
    /// A PWG media name, such as `iso_a4_210x297mm`.
    pub media: Option<String>,
    /// `one-sided`, `two-sided-long-edge` or `two-sided-short-edge`.
    pub sides: Option<String>,
    /// `color` or `monochrome`.
    pub color: Option<String>,
    /// `draft`, `normal` or `high`.
    pub quality: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Job {
    pub id: u32,
    pub printer: String,
    pub title: String,
    /// The app that sent it, from `GIZLET_APP_ID`.
    #[serde(default)]
    pub app: Option<String>,
    pub state: JobState,
    /// IPP job and printer state reasons, such as `media-empty-error` or `offline-report`.
    #[serde(default)]
    pub reasons: Vec<String>,
    #[serde(default)]
    pub message: String,
    pub options: JobOptions,
    pub created: i64,
    #[serde(default)]
    pub finished: Option<i64>,
    /// Pages prepared so far, and in all.
    #[serde(default)]
    pub pages: (u32, u32),
    /// When the job may next be tried.
    #[serde(default)]
    pub next_try: i64,
    /// The printer's ID for the job, once it has it.
    #[serde(default)]
    pub printer_job: Option<i32>,
    /// Seconds from the job's start until the printer had all of it, and until it finished.
    #[serde(default)]
    pub sent_after: Option<f32>,
    #[serde(default)]
    pub done_after: Option<f32>,
    /// The worker's peak memory, in KiB, when the job finished.
    #[serde(default)]
    pub worker_peak_kib: Option<u64>,
    /// When the printer stopped answering, while it does not.
    #[serde(default)]
    pub offline_since: Option<i64>,
    /// Whether the printer may have the job though its answer never came: it is
    /// asked for its jobs before the job is sent again.
    #[serde(default)]
    pub uncertain: bool,
}

/// This process's peak resident memory, in KiB.
pub fn peak_kib() -> Option<u64> {
    #[cfg(unix)]
    {
        let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
        // SAFETY: getrusage fills the struct it is given.
        if unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) } != 0 {
            return None;
        }
        let max = usage.ru_maxrss as u64;
        // Linux counts KiB, macOS bytes.
        Some(if cfg!(target_os = "macos") { max / 1024 } else { max })
    }
    #[cfg(not(unix))]
    None
}

pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Whether a job set to be tried again at NEXT_TRY is due at NOW. One whose
/// time is further off than a retry ever waits was set before the clock went
/// back, as it does over a restart on a device without a clock of its own: it
/// is tried now rather than once the clock reaches that time again.
fn due(next_try: i64, now: i64) -> bool {
    next_try <= now || next_try > now + RETRY
}

/// An exclusive lock on a file, released when dropped.
pub struct Lock(#[allow(dead_code)] File);

impl Lock {
    fn open(path: &Path) -> std::io::Result<File> {
        fs::OpenOptions::new().create(true).truncate(false).write(true).open(path)
    }

    pub fn take(path: &Path) -> std::io::Result<Lock> {
        let file = Lock::open(path)?;
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
                return Err(std::io::Error::last_os_error());
            }
        }
        Ok(Lock(file))
    }

    /// The lock if no one holds it.
    pub fn try_take(path: &Path) -> std::io::Result<Option<Lock>> {
        let file = Lock::open(path)?;
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
                let error = std::io::Error::last_os_error();
                return if error.raw_os_error() == Some(libc::EWOULDBLOCK) { Ok(None) } else { Err(error) };
            }
        }
        Ok(Some(Lock(file)))
    }
}

fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("new");
    fs::write(&tmp, data)?;
    fs::rename(&tmp, path)
}

pub struct Spool {
    dir: PathBuf,
}

impl Spool {
    pub fn new(prefix: &Path) -> Spool {
        Spool { dir: prefix.join("device/print") }
    }

    fn jobs_dir(&self) -> PathBuf {
        self.dir.join("jobs")
    }

    fn file(&self, id: u32, extension: &str) -> PathBuf {
        self.jobs_dir().join(format!("{id}.{extension}"))
    }

    fn lock(&self) -> Result<Lock, String> {
        fs::create_dir_all(self.jobs_dir()).map_err(|e| format!("{}: {e}", self.dir.display()))?;
        Lock::take(&self.dir.join(".lock")).map_err(|e| format!("cannot lock the print queue: {e}"))
    }

    pub fn printers(&self) -> Vec<Printer> {
        let mut list: Vec<Printer> = fs::read(self.dir.join("printers.json")).ok().and_then(|data| serde_json::from_slice(&data).ok()).unwrap_or_default();
        list.sort_by_key(|p| p.name.to_lowercase());
        list
    }

    fn save_printers(&self, printers: &[Printer]) -> Result<(), String> {
        let data = serde_json::to_vec_pretty(printers).map_err(|e| e.to_string())?;
        write_atomic(&self.dir.join("printers.json"), &data).map_err(|e| format!("cannot save the printers: {e}"))
    }

    pub fn printer(&self, name: &str) -> Option<Printer> {
        self.printers().into_iter().find(|p| p.name.eq_ignore_ascii_case(name))
    }

    /// Adds a printer, or returns the one already added at `uri`.
    pub fn add_printer(&self, info: &str, uri: &str, device: Device) -> Result<Printer, String> {
        let _lock = self.lock()?;
        let mut printers = self.printers();
        if let Some(existing) = printers.iter().find(|p| p.uri.eq_ignore_ascii_case(uri) || (!device.uuid.is_empty() && p.device.uuid == device.uuid)) {
            return Ok(existing.clone());
        }
        let taken: Vec<String> = printers.iter().map(|p| p.name.clone()).collect();
        let printer = Printer { name: unique_name(info, &taken), uri: uri.to_string(), device, added: now() };
        printers.push(printer.clone());
        self.save_printers(&printers)?;
        Ok(printer)
    }

    /// Removes a printer and cancels its jobs not yet finished.
    pub fn remove_printer(&self, name: &str) -> Result<Printer, String> {
        let (removed, pending) = {
            let _lock = self.lock()?;
            let mut printers = self.printers();
            let index = printers.iter().position(|p| p.name.eq_ignore_ascii_case(name)).ok_or_else(|| format!("no printer is called {name}"))?;
            let removed = printers.remove(index);
            self.save_printers(&printers)?;
            let pending: Vec<u32> = self.jobs(false).into_iter().filter(|j| j.printer == removed.name).map(|j| j.id).collect();
            (removed, pending)
        };
        for id in pending {
            let _ = self.cancel(id);
        }
        Ok(removed)
    }

    /// The jobs, newest first: those not finished, and with `all` the recent finished ones too.
    pub fn jobs(&self, all: bool) -> Vec<Job> {
        let mut list: Vec<Job> = fs::read_dir(self.jobs_dir())
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
            .filter_map(|e| fs::read(e.path()).ok())
            .filter_map(|data| serde_json::from_slice::<Job>(&data).ok())
            .filter(|j| all || !j.state.finished())
            .collect();
        list.sort_by(|a, b| b.id.cmp(&a.id));
        list
    }

    pub fn job(&self, id: u32) -> Result<Job, String> {
        let data = fs::read(self.file(id, "json")).map_err(|_| format!("no print job {id}"))?;
        serde_json::from_slice(&data).map_err(|e| format!("print job {id}: {e}"))
    }

    fn save(&self, job: &Job) -> Result<(), String> {
        let data = serde_json::to_vec_pretty(job).map_err(|e| e.to_string())?;
        write_atomic(&self.file(job.id, "json"), &data).map_err(|e| format!("cannot save print job {}: {e}", job.id))
    }

    /// Changes a job under the queue's lock and returns it as saved.
    fn update(&self, id: u32, change: impl FnOnce(&mut Job)) -> Result<Job, String> {
        let _lock = self.lock()?;
        let mut job = self.job(id)?;
        change(&mut job);
        self.save(&job)?;
        Ok(job)
    }

    /// Queues a PDF for `printer` and makes sure a worker sends it.
    pub fn submit(&self, printer: &str, pdf: &[u8], options: &JobOptions) -> Result<Job, String> {
        if !pdf.starts_with(b"%PDF-") {
            return Err("the document is not a PDF".into());
        }
        if pdf.len() > MAX_DOCUMENT {
            return Err(format!("the document is larger than {} MB", MAX_DOCUMENT >> 20));
        }
        let printer = self.printer(printer).ok_or_else(|| format!("no printer is called {printer}"))?;
        let job = {
            let _lock = self.lock()?;
            let next_file = self.dir.join("next-id");
            let mut id: u32 = fs::read_to_string(&next_file).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(1);
            while self.file(id, "json").exists() {
                id += 1;
            }
            write_atomic(&next_file, format!("{}\n", id + 1).as_bytes()).map_err(|e| e.to_string())?;
            let title = if options.title.trim().is_empty() { "Untitled".to_string() } else { options.title.trim().chars().take(120).collect() };
            let mut options = options.clone();
            options.copies = options.copies.clamp(1, 99);
            options.title = title.clone();
            let job = Job {
                id,
                printer: printer.name.clone(),
                title,
                app: std::env::var("GIZLET_APP_ID").ok().filter(|a| !a.is_empty()),
                state: JobState::Pending,
                reasons: Vec::new(),
                message: String::new(),
                options,
                created: now(),
                finished: None,
                pages: (0, 0),
                next_try: 0,
                printer_job: None,
                sent_after: None,
                done_after: None,
                worker_peak_kib: None,
                offline_since: None,
                uncertain: false,
            };
            write_atomic(&self.file(id, "pdf"), pdf).map_err(|e| format!("cannot queue the document: {e}"))?;
            self.save(&job)?;
            self.prune();
            job
        };
        self.ensure_worker()?;
        Ok(job)
    }

    /// Cancels a job: at once while it waits, through the worker once it has started.
    pub fn cancel(&self, id: u32) -> Result<Job, String> {
        let _lock = self.lock()?;
        let mut job = self.job(id)?;
        if job.state.finished() {
            return Err(format!("print job {id} is already {}", job.state.word()));
        }
        // A job the printer may have goes through the worker, which asks the printer first.
        if job.state == JobState::Pending && !job.uncertain {
            finish(&mut job, JobState::Canceled, "job-canceled-by-user", "");
            self.save(&job)?;
            self.remove_documents(id);
            return Ok(job);
        }
        File::create(self.file(id, "cancel")).map_err(|e| e.to_string())?;
        drop(_lock);
        self.ensure_worker()?;
        Ok(job)
    }

    fn cancel_asked(&self, id: u32) -> bool {
        self.file(id, "cancel").exists()
    }

    fn remove_documents(&self, id: u32) {
        for extension in ["pdf", "send", "cancel"] {
            let _ = fs::remove_file(self.file(id, extension));
        }
    }

    /// Forgets the oldest finished jobs beyond the history.
    fn prune(&self) {
        for job in self.jobs(true).into_iter().filter(|j| j.state.finished()).skip(HISTORY) {
            self.remove_documents(job.id);
            let _ = fs::remove_file(self.file(job.id, "json"));
        }
    }

    fn worker_lock(&self) -> PathBuf {
        self.dir.join(".worker")
    }

    /// Whether a worker runs now.
    pub fn worker_running(&self) -> bool {
        matches!(Lock::try_take(&self.worker_lock()), Ok(None))
    }

    /// Starts a worker unless one runs.
    pub fn ensure_worker(&self) -> Result<(), String> {
        if cfg!(test) || self.worker_running() {
            return Ok(());
        }
        let prefix = self.dir.parent().and_then(Path::parent).unwrap_or(Path::new("/")).to_path_buf();
        if cfg!(all(feature = "gizlet-os", target_os = "linux")) {
            // A unit name of its own: one that is stopping may still hold the last name.
            let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
            let mut command = std::process::Command::new("/usr/bin/systemd-run");
            command.args(["--quiet", "--collect", "--service-type=exec", "--property=Nice=5", "--expand-environment=no"]);
            command.arg(format!("--unit=gizlet-print-{nanos:x}"));
            let mut assignment = std::ffi::OsString::from("--setenv=GIZLET_PREFIX=");
            assignment.push(&prefix);
            command.arg(assignment);
            if let Some(pdfium) = std::env::var_os("GIZLET_PDFIUM") {
                let mut assignment = std::ffi::OsString::from("--setenv=GIZLET_PDFIUM=");
                assignment.push(pdfium);
                command.arg(assignment);
            }
            let output = command.args(["/usr/bin/gizlet", "print", "worker"]).output().map_err(|e| format!("cannot start the print service: {e}"))?;
            if !output.status.success() && !self.worker_running() {
                return Err(format!("cannot start the print service: {}", String::from_utf8_lossy(&output.stderr).trim()));
            }
            return Ok(());
        }
        // On a computer: the CLI beside this program, in a session of its own.
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let cli = exe.with_file_name(if cfg!(windows) { "gizlet-cli.exe" } else { "gizlet-cli" });
        let program = if cli.exists() { cli } else { exe };
        let mut command = std::process::Command::new(program);
        command.args(["print", "worker"]).env("GIZLET_PREFIX", &prefix);
        let log = File::create(self.dir.join("worker.log")).map_err(|e| e.to_string())?;
        command.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(log);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            unsafe {
                command.pre_exec(|| {
                    libc::setsid();
                    Ok(())
                });
            }
        }
        command.spawn().map(|_| ()).map_err(|e| format!("cannot start the print service: {e}"))
    }

    /// Starts a worker when jobs are left unfinished, as after a restart.
    /// Returns whether there were any.
    pub fn resume(&self) -> Result<bool, String> {
        if self.jobs(false).is_empty() {
            return Ok(false);
        }
        self.ensure_worker()?;
        Ok(true)
    }

    /// Follows a job the printer accepted before the worker stopped, instead of sending it again.
    fn follow_again(&self, job: Job) -> Result<(), String> {
        let printer = self.printer(&job.printer).ok_or_else(|| format!("the printer {} was removed", job.printer))?;
        self.follow(job.id, &printer, job.printer_job, &submitter(&job), Instant::now())
    }

    /// Runs the worker until the queue has been empty for a while.
    pub fn serve(&self) -> Result<(), String> {
        fs::create_dir_all(self.jobs_dir()).map_err(|e| e.to_string())?;
        let Some(worker) = Lock::try_take(&self.worker_lock()).map_err(|e| e.to_string())? else {
            return Ok(());
        };
        // A worker that stopped mid-job leaves it processing. One the printer
        // had accepted is followed there; any other starts again. Each worker
        // gives an offline printer its own hour.
        let mut accepted = Vec::new();
        {
            let _lock = self.lock()?;
            for mut job in self.jobs(false) {
                job.offline_since = None;
                if job.state == JobState::Processing && job.printer_job.is_some() {
                    accepted.push(job.clone());
                } else {
                    job.state = JobState::Pending;
                }
                let _ = self.save(&job);
            }
        }
        for job in accepted {
            let id = job.id;
            if let Err(error) = self.follow_again(job) {
                self.fail(id, &error);
            }
        }
        let mut idle_since = Instant::now();
        loop {
            let next = {
                let lock = self.lock()?;
                let waiting = self.jobs(false);
                let now = now();
                // Cancel requests for jobs that are not running and that the printer cannot have.
                let mut canceled = Vec::new();
                for job in &waiting {
                    if self.cancel_asked(job.id) && !job.uncertain && job.printer_job.is_none() {
                        let mut job = job.clone();
                        finish(&mut job, JobState::Canceled, "job-canceled-by-user", "");
                        let _ = self.save(&job);
                        self.remove_documents(job.id);
                        canceled.push(job.id);
                    }
                }
                let waiting: Vec<Job> = waiting.into_iter().filter(|j| !canceled.contains(&j.id) && !j.state.finished()).collect();
                if waiting.is_empty() && idle_since.elapsed() >= IDLE {
                    // Stop while holding the queue's lock, so a job queued now finds no worker and starts one.
                    drop(worker);
                    drop(lock);
                    return Ok(());
                }
                match waiting.iter().filter(|j| due(j.next_try, now)).min_by_key(|j| j.id) {
                    Some(job) => {
                        let mut job = job.clone();
                        job.state = JobState::Processing;
                        self.save(&job)?;
                        Some(job)
                    }
                    None => None,
                }
            };
            match next {
                Some(job) => {
                    let id = job.id;
                    if let Err(error) = self.process(job) {
                        self.fail(id, &error);
                    }
                    idle_since = Instant::now();
                }
                None => std::thread::sleep(Duration::from_millis(500)),
            }
        }
    }

    fn fail(&self, id: u32, error: &str) {
        eprintln!("gizlet print worker: job {id}: {error}");
        let _ = self.update(id, |job| {
            if !job.state.finished() {
                finish(job, JobState::Aborted, "aborted-by-system", error);
            }
        });
        self.remove_documents(id);
    }

    /// Prepares, sends and follows one job, leaving it finished or waiting to be tried again.
    fn process(&self, mut job: Job) -> Result<(), String> {
        let started = Instant::now();
        let Some(printer) = self.printer(&job.printer) else {
            return Err(format!("the printer {} was removed", job.printer));
        };
        let id = job.id;
        let canceled = || self.cancel_asked(id);
        // The last request's answer was lost: the printer may have the job already.
        if job.uncertain {
            match find_submitted(&printer, &submitter(&job)) {
                Lookup::Found(remote) => {
                    self.update(id, |job| {
                        job.uncertain = false;
                        job.printer_job = Some(remote);
                        job.offline_since = None;
                    })?;
                    return self.follow(id, &printer, Some(remote), &submitter(&job), started);
                }
                Lookup::Unreachable(error) => return self.retry(job, "offline-report", &error),
                // Not listed: the printer may still have printed it and
                // forgotten it, so it is never sent again on a guess. A job
                // being canceled has nothing left to cancel there.
                Lookup::Absent if canceled() => return self.finish_canceled(id),
                Lookup::Absent => {
                    return Err("the printer may have received the job but no longer lists it; check it, then print again".into());
                }
                Lookup::Unknown(error) => {
                    return Err(format!("the printer may have received the job but does not list its jobs ({error}); check it, then print again"));
                }
            }
        }
        if canceled() {
            return self.finish_canceled(id);
        }
        let output = Output::for_device(&printer.device).ok_or("the printer reads no format Gizlet OS can send")?;
        let send = self.file(job.id, "send");
        let pdf = fs::read(self.file(job.id, "pdf")).map_err(|e| format!("the document is gone: {e}"))?;
        // The request: Print-Job's attributes, then the document as the printer reads it.
        let mut request = Message::request(ipp::OP_PRINT_JOB, "printer-uri", &printer.uri);
        request.version = printer.device.version();
        // A name of its own, by which the printer's job list shows whether it has this job.
        request.add_text(GROUP_OPERATION, ipp::TAG_NAME, "requesting-user-name", &submitter(&job));
        request.add_text(GROUP_OPERATION, ipp::TAG_NAME, "job-name", &job.title);
        request.add_text(GROUP_OPERATION, ipp::TAG_MIME, "document-format", output.mime());
        let options = &job.options;
        if let Some(media) = &options.media {
            request.add_keywords(GROUP_JOB, "media", &[media]);
        }
        if let Some(sides) = options.sides.as_deref().filter(|_| printer.device.duplex) {
            request.add_keywords(GROUP_JOB, "sides", &[sides]);
        }
        if let Some(color) = options.color.as_deref().filter(|_| printer.device.color) {
            request.add_keywords(GROUP_JOB, "print-color-mode", &[color]);
        }
        if let Some(quality) = &options.quality {
            let value = match quality.as_str() {
                "draft" => 3,
                "high" => 5,
                _ => 4,
            };
            request.add(GROUP_JOB, ipp::TAG_ENUM, "print-quality", vec![ipp::Value::Integer(value)]);
        }
        {
            let mut out = BufWriter::with_capacity(1 << 16, File::create(&send).map_err(|e| e.to_string())?);
            match output {
                Output::Pdf => {
                    if options.copies > 1 {
                        request.add_int(GROUP_JOB, ipp::TAG_INTEGER, "copies", options.copies as i32);
                    }
                    out.write_all(&request.encode()).map_err(|e| e.to_string())?;
                    out.write_all(&pdf).map_err(|e| e.to_string())?;
                }
                Output::Raster(format) => {
                    out.write_all(&request.encode()).map_err(|e| e.to_string())?;
                    let document = Document::open(&pdf)?;
                    let settings = Settings::new(&printer.device, format, options);
                    let mut last = Instant::now();
                    let result = render::render(&document, &settings, format, &mut out, |done, total| {
                        if last.elapsed() >= Duration::from_millis(500) || done == total {
                            last = Instant::now();
                            let _ = self.update(id, |job| job.pages = (done as u32, total as u32));
                        }
                        !canceled()
                    });
                    if let Err(error) = result {
                        if canceled() {
                            return self.finish_canceled(id);
                        }
                        return Err(format!("cannot prepare the document: {error}"));
                    }
                }
            }
            out.flush().map_err(|e| e.to_string())?;
        }
        job = self.job(job.id)?;
        if canceled() {
            return self.finish_canceled(job.id);
        }
        self.send_and_follow(job, &printer, &send, started)
    }

    fn finish_canceled(&self, id: u32) -> Result<(), String> {
        self.update(id, |job| finish(job, JobState::Canceled, "job-canceled-by-user", ""))?;
        self.remove_documents(id);
        Ok(())
    }

    fn send_and_follow(&self, job: Job, printer: &Printer, send: &Path, started: Instant) -> Result<(), String> {
        let id = job.id;
        let user = submitter(&job);
        let canceled = || self.cancel_asked(id);
        // Until the printer answers, it may have the job: a worker that stops
        // in between, or a cancellation, asks the printer for it first.
        let job = self.update(id, |job| job.uncertain = true)?;
        let certain = |job: &mut Job| job.uncertain = false;
        let response = match transport::post_file(&printer.uri, send, &canceled) {
            Ok(body) => body,
            Err(transport::SendError::Canceled) => {
                // The printer may have it all: the worker looks for it there and cancels it.
                let _ = fs::remove_file(send);
                self.update(id, |job| {
                    job.state = JobState::Pending;
                    job.next_try = 0;
                })?;
                return Ok(());
            }
            Err(transport::SendError::Unreachable(error)) => return self.retry(self.update(id, certain)?, "offline-report", &error),
            Err(transport::SendError::Uncertain(error)) => {
                return self.retry(job, "offline-report", &format!("no answer after sending the job, so the printer is asked for it before it is sent again: {error}"));
            }
            Err(transport::SendError::Failed(error)) => {
                self.update(id, certain)?;
                return Err(error);
            }
        };
        let (response, _) = Message::decode(&response).map_err(|e| format!("the printer's answer to the job is not IPP ({e}); check whether it printed"))?;
        match response.code {
            // Busy or not accepting jobs: later.
            0x0506 | 0x0507 => return self.retry(self.update(id, certain)?, "printer-busy-report", &response.status_text()),
            _ if !response.ok() => {
                self.update(id, certain)?;
                return Err(format!("the printer refused the job: {}", response.status_text()));
            }
            _ => {}
        }
        let printer_job = response.find("job-id").and_then(|a| a.int());
        let sent_after = started.elapsed().as_secs_f32();
        self.update(id, |job| {
            job.uncertain = false;
            job.printer_job = printer_job;
            job.offline_since = None;
            job.sent_after = Some(sent_after);
            job.reasons = vec!["job-printing".into()];
            job.message.clear();
        })?;
        let _ = fs::remove_file(send);
        self.follow(id, printer, printer_job, &user, started)
    }

    /// Puts a job back to wait for its printer, or gives up once it has not
    /// answered for an hour.
    fn retry(&self, job: Job, reason: &str, error: &str) -> Result<(), String> {
        let _ = fs::remove_file(self.file(job.id, "send"));
        let since = job.offline_since.unwrap_or_else(now);
        if now() - since > GIVE_UP {
            return Err(format!("the printer did not answer for an hour: {error}"));
        }
        self.update(job.id, |job| {
            job.offline_since = Some(since);
            job.state = JobState::Pending;
            job.reasons = vec![reason.into()];
            job.message = error.into();
            job.next_try = now() + RETRY;
            job.pages = (0, job.pages.1);
        })?;
        Ok(())
    }

    /// Asks the printer how the job goes until it ends there.
    /// `user` is the job's submitter: printers that keep jobs to their owner
    /// answer about, and cancel, a job only for it.
    fn follow(&self, id: u32, printer: &Printer, printer_job: Option<i32>, user: &str, started: Instant) -> Result<(), String> {
        let mut failures = 0;
        let follow_started = Instant::now();
        let mut unreachable_since: Option<Instant> = None;
        // Set once the printer refused to cancel, as for a job it has finished.
        let mut cancel_refused = false;
        loop {
            std::thread::sleep(FOLLOW);
            let mut canceling = None;
            if self.cancel_asked(id) && !cancel_refused {
                let Some(remote) = printer_job else { return self.finish_canceled(id) };
                match remote_job(printer, user, ipp::OP_CANCEL_JOB, remote) {
                    Ok(response) if response.ok() => return self.finish_canceled(id),
                    // The printer has finished it, or forgotten it: its state below says how it ended.
                    Ok(_) => cancel_refused = true,
                    // Not reached: the request stays and is sent again.
                    Err(error) => canceling = Some(format!("canceling: {error}")),
                }
            }
            let state = device::state(&printer.uri, printer.device.version(), super::QUERY_TIMEOUT);
            let job_state = printer_job.map(|remote| remote_job(printer, user, ipp::OP_GET_JOB_ATTRIBUTES, remote).and_then(|r| if r.ok() { Ok(r) } else { Err(r.status_text()) }));
            let reached = state.is_ok() || matches!(job_state, Some(Ok(_)));
            match (reached, unreachable_since) {
                (true, _) => unreachable_since = None,
                (false, None) => unreachable_since = Some(Instant::now()),
                (false, Some(since)) if since.elapsed() > Duration::from_secs(GIVE_UP as u64) => {
                    return Err("lost contact with the printer for an hour after sending the job; check whether it printed".into());
                }
                _ => {}
            }
            let (state_code, job_reasons, job_message) = match job_state {
                Some(Ok(response)) => {
                    failures = 0;
                    let reasons: Vec<String> = response.find("job-state-reasons").map(|a| a.texts().map(String::from).collect()).unwrap_or_default();
                    let message = response.find("job-printer-state-message").and_then(|a| a.text()).unwrap_or_default().to_string();
                    (response.find("job-state").and_then(|a| a.int()), reasons, message)
                }
                Some(Err(_)) | None => {
                    failures += 1;
                    (None, Vec::new(), String::new())
                }
            };
            let mut reasons: Vec<String> = job_reasons.into_iter().filter(|r| r != "none").collect();
            let mut message = job_message;
            match &state {
                Ok(device) => {
                    for reason in &device.reasons {
                        if !reasons.contains(reason) {
                            reasons.push(reason.clone());
                        }
                    }
                    if message.is_empty() {
                        message = device.message.clone();
                    }
                }
                Err(error) => {
                    reasons.push("offline-report".into());
                    message = error.clone();
                }
            }
            let done = |job: &mut Job, state: JobState, reason: &str| {
                job.done_after = Some(started.elapsed().as_secs_f32());
                job.worker_peak_kib = peak_kib();
                finish(job, state, reason, "");
            };
            match state_code {
                Some(9) => {
                    self.update(id, |job| done(job, JobState::Completed, "job-completed-successfully"))?;
                    self.remove_documents(id);
                    return Ok(());
                }
                Some(7) => {
                    self.update(id, |job| done(job, JobState::Canceled, "job-canceled-at-device"))?;
                    self.remove_documents(id);
                    return Ok(());
                }
                Some(8) => {
                    let reason = message.clone();
                    self.update(id, |job| {
                        done(job, JobState::Aborted, "aborted-by-system");
                        job.message = reason;
                    })?;
                    self.remove_documents(id);
                    return Ok(());
                }
                _ => {}
            }
            // A printer that does not report jobs, or no longer reports this
            // one: done once it is idle again without an error.
            let idle = matches!(&state, Ok(d) if d.state == Some(device::PrinterState::Idle) && d.reasons.iter().all(|r| !r.ends_with("-error")));
            let untracked = printer_job.is_none() || failures >= 3;
            if untracked && idle && follow_started.elapsed() > FOLLOW * 2 {
                self.update(id, |job| done(job, JobState::Completed, "job-completed-successfully"))?;
                self.remove_documents(id);
                return Ok(());
            }
            if follow_started.elapsed() > FOLLOW_LIMIT {
                return Err("the printer did not finish the job in a day; check the printer".into());
            }
            if let Some(canceling) = canceling {
                message = canceling;
            }
            self.update(id, |job| {
                job.reasons = if reasons.is_empty() { vec!["job-printing".into()] } else { reasons.clone() };
                job.message = message.clone();
            })?;
        }
    }
}

fn finish(job: &mut Job, state: JobState, reason: &str, message: &str) {
    job.state = state;
    job.reasons = vec![reason.to_string()];
    job.message = message.to_string();
    job.finished = Some(now());
}

/// Asks the printer about, or cancels, its job `remote`. An error means the
/// printer was not reached or did not answer IPP; its answer may still refuse.
fn remote_job(printer: &Printer, user: &str, operation: u16, remote: i32) -> Result<Message, String> {
    let uri = printer.uri.as_str();
    let mut request = Message::request(operation, "printer-uri", uri);
    request.version = printer.device.version();
    request.add_int(GROUP_OPERATION, ipp::TAG_INTEGER, "job-id", remote);
    request.add_text(GROUP_OPERATION, ipp::TAG_NAME, "requesting-user-name", user);
    if operation == ipp::OP_GET_JOB_ATTRIBUTES {
        request.add_keywords(GROUP_OPERATION, "requested-attributes", &["job-state", "job-state-reasons", "job-printer-state-message"]);
    }
    let body = transport::remote(uri, &request.encode(), super::QUERY_TIMEOUT)?;
    let (response, _) = Message::decode(&body).map_err(|e| e.to_string())?;
    Ok(response)
}

/// The requesting-user-name a job is sent with: unique to the job, so the
/// printer's job list shows whether it has it.
fn submitter(job: &Job) -> String {
    format!("gizlet-{}-{}", job.id, job.created)
}

enum Lookup {
    Found(i32),
    Absent,
    Unreachable(String),
    /// The printer answers but does not list its jobs.
    Unknown(String),
}

/// Whether the printer has a job sent as `user`, from its list of jobs.
fn find_submitted(printer: &Printer, user: &str) -> Lookup {
    let mut request = Message::request(ipp::OP_GET_JOBS, "printer-uri", &printer.uri);
    request.version = printer.device.version();
    request.add_text(GROUP_OPERATION, ipp::TAG_NAME, "requesting-user-name", user);
    request.add_keywords(GROUP_OPERATION, "which-jobs", &["all"]);
    request.add_keywords(GROUP_OPERATION, "requested-attributes", &["job-id", "job-originating-user-name"]);
    let body = match transport::remote(&printer.uri, &request.encode(), super::QUERY_TIMEOUT) {
        Ok(body) => body,
        Err(error) => return Lookup::Unreachable(error),
    };
    let response = match Message::decode(&body) {
        Ok((response, _)) if response.ok() => response,
        Ok((response, _)) => return Lookup::Unknown(response.status_text()),
        Err(error) => return Lookup::Unknown(error.to_string()),
    };
    // A printer that lists no jobs at all may have printed this one and
    // forgotten it: its absence proves nothing.
    if response.each(GROUP_JOB).next().is_none() {
        return Lookup::Unknown("the printer keeps no job history".into());
    }
    for group in response.each(GROUP_JOB) {
        let owner = group.attributes.iter().find(|a| a.name == "job-originating-user-name").and_then(|a| a.text());
        let id = group.attributes.iter().find(|a| a.name == "job-id").and_then(|a| a.int());
        if let (Some(owner), Some(id)) = (owner, id) {
            if owner == user {
                return Lookup::Found(id);
            }
        }
    }
    Lookup::Absent
}

/// A printer name for `info`: letters, digits, `-` and `_`, unlike the names in `taken`.
pub fn unique_name(info: &str, taken: &[String]) -> String {
    let mut base = String::new();
    for c in info.chars() {
        let c = if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' };
        if c == '_' && (base.is_empty() || base.ends_with('_')) {
            continue;
        }
        base.push(c);
    }
    let mut base: String = base.trim_end_matches('_').chars().take(48).collect();
    if base.is_empty() {
        base = "Printer".into();
    }
    let free = |name: &str| !taken.iter().any(|t| t.eq_ignore_ascii_case(name));
    if free(&base) {
        return base;
    }
    (2..).map(|n| format!("{base}_{n}")).find(|name| free(name)).expect("a free name")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spool(name: &str) -> (PathBuf, Spool) {
        let prefix = std::env::temp_dir().join(format!("gizlet-print-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&prefix);
        let spool = Spool::new(&prefix);
        (prefix, spool)
    }

    #[test]
    fn a_job_waits_for_its_retry_unless_the_clock_went_back() {
        let now = 1_776_109_000;
        assert!(due(0, now), "a new job");
        assert!(due(now, now));
        assert!(!due(now + 1, now), "waiting for the printer");
        assert!(!due(now + RETRY, now), "the longest a retry waits");
        // Set in a boot whose clock ran further than this one's has: a restart
        // set the clock back, and the job is tried at once.
        assert!(due(now + RETRY + 1, now));
        assert!(due(now + 400, now));
    }

    #[test]
    fn names_are_plain_and_unique() {
        assert_eq!(unique_name("HP Color LaserJet MFP M277dw", &[]), "HP_Color_LaserJet_MFP_M277dw");
        assert_eq!(unique_name("  Brother — HL/L2350 #1 ", &[]), "Brother_HL_L2350_1");
        assert_eq!(unique_name("打印机", &[]), "Printer");
        assert_eq!(unique_name("", &["Printer".into(), "printer_2".into()]), "Printer_3");
    }

    #[test]
    fn printers_are_added_once_and_removed_with_their_jobs() {
        let (prefix, spool) = spool("printers");
        let device = Device { name: "Office".into(), uuid: "1234".into(), formats: vec!["application/pdf".into()], ..Device::default() };
        let added = spool.add_printer("Office", "ipp://office.local:631/ipp/print", device.clone()).unwrap();
        assert_eq!(added.name, "Office");
        // The same printer at another address is the same printer.
        assert_eq!(spool.add_printer("Office", "ipps://office.local:631/ipp/print", device.clone()).unwrap(), added);
        let other = spool.add_printer("Office", "ipp://lab.local/ipp/print", Device::default()).unwrap();
        assert_eq!(other.name, "Office_2");
        assert_eq!(spool.printers().len(), 2);
        assert!(spool.submit("Office", b"not a pdf", &JobOptions::default()).is_err());
        assert!(spool.submit("Nowhere", b"%PDF-1.4", &JobOptions::default()).is_err());
        spool.remove_printer("office").unwrap();
        assert_eq!(spool.printers().iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["Office_2"]);
        let _ = fs::remove_dir_all(prefix);
    }

    #[test]
    fn a_waiting_job_is_canceled_at_once_and_history_is_kept_short() {
        let (prefix, spool) = spool("jobs");
        fs::create_dir_all(spool.jobs_dir()).unwrap();
        let job = |id: u32, state: JobState| Job {
            id,
            printer: "Office".into(),
            title: format!("Job {id}"),
            app: None,
            state,
            reasons: Vec::new(),
            message: String::new(),
            options: JobOptions::default(),
            created: now(),
            finished: None,
            pages: (0, 0),
            next_try: 0,
            printer_job: None,
            sent_after: None,
            done_after: None,
            worker_peak_kib: None,
            offline_since: None,
            uncertain: false,
        };
        spool.save(&job(1, JobState::Pending)).unwrap();
        fs::write(spool.file(1, "pdf"), b"%PDF-1.4").unwrap();
        let canceled = spool.cancel(1).unwrap();
        assert_eq!((canceled.state, canceled.reasons.as_slice()), (JobState::Canceled, &["job-canceled-by-user".to_string()][..]));
        assert!(!spool.file(1, "pdf").exists());
        assert!(spool.cancel(1).unwrap_err().contains("already canceled"));
        // A job whose last answer was lost goes through the worker, which asks the printer first.
        let mut uncertain = job(30, JobState::Pending);
        uncertain.uncertain = true;
        spool.save(&uncertain).unwrap();
        assert_eq!(spool.cancel(30).unwrap().state, JobState::Pending);
        assert!(spool.cancel_asked(30));
        fs::remove_file(spool.file(30, "json")).unwrap();
        // A job being sent is canceled by the worker.
        spool.save(&job(2, JobState::Processing)).unwrap();
        assert_eq!(spool.cancel(2).unwrap().state, JobState::Processing);
        assert!(spool.cancel_asked(2));
        for id in 3..30 {
            spool.save(&job(id, JobState::Completed)).unwrap();
        }
        spool.prune();
        let all = spool.jobs(true);
        assert_eq!(all.iter().filter(|j| j.state.finished()).count(), HISTORY);
        assert_eq!(spool.jobs(false).iter().map(|j| j.id).collect::<Vec<_>>(), [2]);
        let _ = fs::remove_dir_all(prefix);
    }
}
