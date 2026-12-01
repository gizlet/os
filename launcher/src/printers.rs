//! Settings → Printers: the printers added, the queue and the printers
//! nearby. Everything that talks to a printer or the network runs on a
//! worker thread, so the page never waits for a printer that is off.

use gizlet_launcher::print::{self, device::Device, mdns::Found, spool::{Job, JobState, Printer, Spool}, Status};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};

/// How often the page reads the queue and asks the printers how they are.
pub const REFRESH: f64 = 3.0;

/// A change the page asked for.
#[derive(Clone, Debug)]
pub enum Op {
    Add(Found),
    AddUri(String),
    Remove(String),
    TestPage(String),
    Cancel(u32),
}

/// What a finished change says.
pub enum Done {
    Added(String),
    Removed(String),
    TestPage,
    Canceled,
    Failed(String),
}

/// A printer as the page shows it.
#[derive(Clone, Debug)]
pub struct Shown {
    pub printer: Printer,
    /// Its status, once it has answered or failed to.
    pub status: Option<Status>,
}

struct Refreshed {
    printers: Vec<Shown>,
    jobs: Vec<Job>,
}

pub struct PrintersUi {
    pub printers: Vec<Shown>,
    pub jobs: Vec<Job>,
    /// Printers found nearby, once a search has finished.
    pub found: Option<Vec<Found>>,
    /// The change running now, as the page names it.
    pub busy: Option<String>,
    pub searching: bool,
    refresh: Option<Receiver<Refreshed>>,
    search: Option<Receiver<Result<Vec<Found>, String>>>,
    work: Option<Receiver<Done>>,
    asked: f64,
    /// `GIZLET_FAKE_DEVICES=1`: printers simulated in memory.
    simulated: bool,
    prefix: PathBuf,
}

impl PrintersUi {
    pub fn new(prefix: PathBuf) -> PrintersUi {
        let simulated = std::env::var("GIZLET_FAKE_DEVICES").is_ok_and(|v| v == "1");
        PrintersUi {
            printers: Vec::new(),
            jobs: Vec::new(),
            found: None,
            busy: None,
            searching: false,
            refresh: None,
            search: None,
            work: None,
            asked: f64::NEG_INFINITY,
            simulated,
            prefix,
        }
    }

    /// Reads the queue and asks each printer for its state, at most every few seconds.
    pub fn refresh(&mut self, now: f64, force: bool) {
        if self.refresh.is_some() || (!force && now - self.asked < REFRESH) {
            return;
        }
        self.asked = now;
        if self.simulated {
            if self.printers.is_empty() {
                let (printers, jobs) = simulated();
                self.printers = printers;
                self.jobs = jobs;
            }
            return;
        }
        let spool = Spool::new(&self.prefix);
        // The queue is on the card: read it at once, then the printers' state.
        let printers = spool.printers();
        self.jobs = recent(spool.jobs(true));
        let known: Vec<Shown> = printers
            .iter()
            .map(|p| Shown { printer: p.clone(), status: self.printers.iter().find(|s| s.printer.name == p.name).and_then(|s| s.status.clone()) })
            .collect();
        self.printers = known;
        let (send, receive) = mpsc::channel();
        let prefix = self.prefix.clone();
        std::thread::spawn(move || {
            let shown = std::thread::scope(|scope| {
                let asks: Vec<_> = printers
                    .iter()
                    .map(|p| scope.spawn(|| Status::of_answer(&print::device::state(&p.uri, p.device.version(), print::QUERY_TIMEOUT))))
                    .collect();
                printers.iter().zip(asks).map(|(p, ask)| Shown { printer: p.clone(), status: ask.join().ok() }).collect()
            });
            let _ = send.send(Refreshed { printers: shown, jobs: recent(Spool::new(&prefix).jobs(true)) });
        });
        self.refresh = Some(receive);
    }

    /// Looks for printers on the network.
    pub fn search(&mut self) {
        if self.searching {
            return;
        }
        self.searching = true;
        self.found = None;
        let (send, receive) = mpsc::channel();
        let simulated = self.simulated;
        std::thread::spawn(move || {
            let found = if simulated {
                std::thread::sleep(std::time::Duration::from_millis(600));
                Ok(vec![Found {
                    name: "HP Color LaserJet MFP M277dw".into(),
                    host: "NPIC574FF.local".into(),
                    ipp_port: Some(631),
                    ipps_port: Some(631),
                    resource: "ipp/print".into(),
                    airprint: true,
                    color: true,
                    duplex: true,
                    ..Found::default()
                }])
            } else {
                print::mdns::browse(print::BROWSE_TIME)
            };
            let _ = send.send(found);
        });
        self.search = Some(receive);
    }

    pub fn busy(&self) -> bool {
        self.work.is_some()
    }

    /// Starts a change, unless another runs.
    pub fn send(&mut self, op: Op, label: String) {
        if self.busy() {
            return;
        }
        self.busy = Some(label);
        let (send, receive) = mpsc::channel();
        let prefix = self.prefix.clone();
        if self.simulated {
            let done = match &op {
                Op::Add(found) => {
                    self.printers.push(Shown { printer: fake_printer(&found.name, &found.uris()[0]), status: Some(Status::Ready) });
                    Done::Added(found.name.clone())
                }
                Op::AddUri(uri) => Done::Failed(format!("{uri} did not answer")),
                Op::Remove(name) => {
                    self.printers.retain(|p| &p.printer.name != name);
                    Done::Removed(name.clone())
                }
                Op::TestPage(_) => Done::TestPage,
                Op::Cancel(id) => {
                    for job in self.jobs.iter_mut().filter(|j| j.id == *id) {
                        job.state = JobState::Canceled;
                    }
                    Done::Canceled
                }
            };
            let _ = send.send(done);
        } else {
            std::thread::spawn(move || {
                let done = match op {
                    Op::Add(found) => print::add_found(&prefix, &found).map(|p| Done::Added(p.device.name)),
                    Op::AddUri(uri) => print::add_uri(&prefix, &uri, None).map(|p| Done::Added(p.device.name)),
                    Op::Remove(name) => print::remove(&prefix, &name).map(|p| Done::Removed(p.device.name)),
                    Op::TestPage(name) => print::test_page(&prefix, &name).map(|_| Done::TestPage),
                    Op::Cancel(id) => Spool::new(&prefix).cancel(id).map(|_| Done::Canceled),
                };
                let _ = send.send(done.unwrap_or_else(Done::Failed));
            });
        }
        self.work = Some(receive);
    }

    /// Takes in finished work. Returns what a change said, and whether anything changed.
    pub fn poll(&mut self, now: f64) -> (Option<Done>, bool) {
        let mut changed = false;
        if let Some(receive) = &self.refresh {
            match receive.try_recv() {
                Ok(refreshed) => {
                    self.printers = refreshed.printers;
                    self.jobs = refreshed.jobs;
                    self.refresh = None;
                    changed = true;
                }
                Err(TryRecvError::Disconnected) => self.refresh = None,
                Err(TryRecvError::Empty) => {}
            }
        }
        if let Some(receive) = &self.search {
            match receive.try_recv() {
                Ok(found) => {
                    self.found = Some(found.unwrap_or_default());
                    self.searching = false;
                    self.search = None;
                    changed = true;
                }
                Err(TryRecvError::Disconnected) => {
                    self.found = Some(Vec::new());
                    self.searching = false;
                    self.search = None;
                }
                Err(TryRecvError::Empty) => {}
            }
        }
        let mut done = None;
        if let Some(receive) = &self.work {
            match receive.try_recv() {
                Ok(d) => done = Some(d),
                Err(TryRecvError::Disconnected) => done = Some(Done::Failed("the printing worker stopped".into())),
                Err(TryRecvError::Empty) => {}
            }
        }
        if done.is_some() {
            self.work = None;
            self.busy = None;
            changed = true;
            // Show the change at once.
            self.refresh(now, true);
        }
        (done, changed)
    }

    /// The printers found nearby that are not added yet.
    pub fn nearby(&self) -> Vec<&Found> {
        let Some(found) = &self.found else { return Vec::new() };
        found
            .iter()
            .filter(|f| !self.printers.iter().any(|p| f.matches(&p.printer.uri) || (!f.uuid.is_empty() && p.printer.device.uuid == f.uuid)))
            .collect()
    }
}

/// The jobs not finished and the three that finished last.
fn recent(jobs: Vec<Job>) -> Vec<Job> {
    let mut finished = 0;
    jobs.into_iter()
        .filter(|j| {
            if j.state.finished() {
                finished += 1;
                finished <= 3
            } else {
                true
            }
        })
        .collect()
}

fn fake_printer(name: &str, uri: &str) -> Printer {
    Printer {
        name: gizlet_launcher::print::spool::unique_name(name, &[]),
        uri: uri.into(),
        device: Device { name: name.into(), formats: vec!["application/pdf".into()], color: true, duplex: true, ..Device::default() },
        added: 0,
    }
}

fn simulated() -> (Vec<Shown>, Vec<Job>) {
    let printers = vec![
        Shown { printer: fake_printer("Brother HL-L2350DW", "ipp://BRW1C.local:631/ipp/print"), status: Some(Status::OutOfPaper) },
        Shown { printer: fake_printer("Canon PIXMA G3010", "ipps://canon.local:443/ipp/print"), status: Some(Status::Printing) },
    ];
    let job = |id: u32, printer: &str, title: &str, state: JobState, pages: (u32, u32)| Job {
        id,
        printer: gizlet_launcher::print::spool::unique_name(printer, &[]),
        title: title.into(),
        app: None,
        state,
        reasons: Vec::new(),
        message: String::new(),
        options: Default::default(),
        created: 0,
        finished: None,
        pages,
        next_try: 0,
        printer_job: None,
        sent_after: None,
        done_after: None,
        worker_peak_kib: None,
        offline_since: None,
        uncertain: false,
    };
    let jobs = vec![
        job(12, "Canon PIXMA G3010", "Animal Words worksheet", JobState::Processing, (1, 2)),
        job(11, "Canon PIXMA G3010", "Gizlet OS test page", JobState::Completed, (1, 1)),
    ];
    (printers, jobs)
}
