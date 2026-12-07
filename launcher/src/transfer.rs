//! Wi-Fi Transfer's page: starts the service while the page is open, follows
//! what it reports, keeps the handheld awake, closes itself after ten idle
//! minutes, and asks before installing a `.gzl` a browser sent.
//!
//! A package to install is first copied where browsers cannot reach it
//! (`<prefix>/device/files-staging`), and the question shows, and A installs,
//! that copy: a browser cannot swap the file between the question and the answer.

use gizlet_launcher::apps::{self, Kind, Library, Manifest};
#[cfg(unix)]
use gizlet_launcher::files::fs::{self, Place};
use gizlet_launcher::files::{Client, PlaceId, FromServer, Hello, InstallPhase, InstallRequest, InstallState, Link, LinkEvent, Ready, Received, ToServer, Transfer};
use gizlet_launcher::network::{Kind as LinkKind, Link as NetLink};
use gizlet_launcher::store::Store;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;

/// The awake lease on gizlet-power's socket, held while the page is open.
#[cfg(unix)]
type Lease = std::os::unix::net::UnixStream;
#[cfg(not(unix))]
type Lease = ();
/// The data partition keeps this much free for the system, staged packages included.
const SYSTEM_RESERVE: u64 = 256 << 20;

/// The page closes after this long with no request, transfer or install.
pub const IDLE_SECONDS: f64 = 600.0;
/// A transfer with no progress for this long is no longer shown or waited
/// for: its browser went away, though it may come back and go on.
const STALLED_SECONDS: f64 = 90.0;
/// The uploads the page lists as received.
const RECENT: usize = 5;

/// A transfer in progress, with its speed.
#[derive(Clone, Debug)]
pub struct Moving {
    pub transfer: Transfer,
    /// Bytes a second, smoothed.
    pub speed: f64,
    last: (f64, u64),
    /// When the service last reported it.
    seen: f64,
}

/// A `.gzl` a browser asked the handheld to install, copied out of its
/// reach, waiting for A or B.
pub struct Pending {
    pub request: InstallRequest,
    /// The copy in the staging folder that the question describes and A installs.
    pub file: PathBuf,
    pub manifest: Manifest,
    pub size: u64,
    /// Which browser asked.
    pub agent: String,
}

pub enum Phase {
    /// The handheld has no Wi-Fi or Ethernet connection; the service waits for one.
    Offline,
    Starting,
    Running,
    Failed(String),
}

/// What an install ended with, for the Launcher to say.
pub enum Installed {
    App(String),
    Service(String),
    Failed(String),
}

/// A package copied for an install question, or why it could not be.
struct Staged {
    generation: u64,
    request: InstallRequest,
    result: Result<(PathBuf, Manifest, u64), String>,
}

pub struct TransferUi {
    link: Option<Link>,
    pub phase: Phase,
    pub ready: Option<Ready>,
    pub clients: Vec<Client>,
    pub moving: Vec<Moving>,
    pub received: VecDeque<Received>,
    pub pending: VecDeque<Pending>,
    /// The install running, and its answer to come.
    pub installing: Option<(Pending, Receiver<Result<Kind, String>>)>,
    lease: Option<Lease>,
    last_activity: f64,
    home: PathBuf,
    tf2: Option<PathBuf>,
    /// The data root, which holds the staging folder.
    prefix: PathBuf,
    /// Changes each time the service starts or stops, so a copy finished
    /// for a page since closed is thrown away.
    generation: u64,
    staged: (Sender<Staged>, Receiver<Staged>),
    /// Bytes being copied into the staging folder, which free space does not show yet.
    staging: Arc<AtomicU64>,
}

impl Default for TransferUi {
    fn default() -> Self {
        TransferUi {
            link: None,
            phase: Phase::Offline,
            ready: None,
            clients: Vec::new(),
            moving: Vec::new(),
            received: VecDeque::new(),
            pending: VecDeque::new(),
            installing: None,
            lease: None,
            last_activity: 0.0,
            home: PathBuf::new(),
            tf2: None,
            prefix: PathBuf::new(),
            generation: 0,
            staged: mpsc::channel(),
            staging: Arc::default(),
        }
    }
}

/// Whether the device has a connection the service answers on.
pub fn online(network: &[NetLink]) -> bool {
    if !gizlet_launcher::network::SUPPORTED {
        return true;
    }
    network.iter().any(|link| match link.kind {
        LinkKind::Wifi | LinkKind::Ethernet => true,
        LinkKind::Other => !cfg!(feature = "gizlet-os"),
        LinkKind::Cellular => false,
    })
}

fn staging_dir(prefix: &Path) -> PathBuf {
    prefix.join("device/files-staging")
}

/// Copies the package at `path` under the place `root` into `dir` and reads
/// its manifest. The copy must leave the data partition its system reserve,
/// counting the copies other workers are making (`staging`).
#[cfg(unix)]
fn stage(root: PathBuf, id: PlaceId, path: &str, dir: &Path, name: &str, staging: &AtomicU64) -> Result<(PathBuf, Manifest, u64), String> {
    use std::io::Read;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    let place = Place::new(id, root);
    let parts = fs::split(path).map_err(|e| e.message().to_string())?;
    let (source, stat) = place.open_file(&parts).map_err(|e| e.message().to_string())?;
    let size = stat.size;
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let free = std::fs::File::open(dir).and_then(|d| fs::space_of(d.as_raw_fd())).map_err(|e| format!("{}: {e}", dir.display()))?.free;
    let before = staging.fetch_add(size, Ordering::SeqCst);
    let copied = if before.saturating_add(size).saturating_add(SYSTEM_RESERVE) > free {
        Err(format!("the handheld has no room to check this {} package", crate::i18n::human_size(size)))
    } else {
        let staged = dir.join(name);
        let copy = (|| {
            use std::io::Write;
            let mut out = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&staged)?;
            // As much as the file held when opened, even if it grows meanwhile, a
            // block at a time; uploads share the partition, so the reserve is checked before each.
            let (mut source, mut copied, mut block) = (source.take(size), 0u64, vec![0u8; 4 << 20]);
            loop {
                let n = source.read(&mut block)?;
                if n == 0 {
                    return Ok(copied);
                }
                if fs::space_of(out.as_raw_fd())?.free < n as u64 + SYSTEM_RESERVE {
                    return Err(std::io::Error::other("the handheld ran out of room"));
                }
                out.write_all(&block[..n])?;
                copied += n as u64;
            }
        })();
        match copy.map_err(|e| format!("cannot copy {path}: {e}")).and_then(|copied| apps::package_manifest(&staged).map(|manifest| (manifest, copied))) {
            Ok((manifest, copied)) => Ok((staged, manifest, copied)),
            Err(error) => {
                let _ = std::fs::remove_file(&staged);
                Err(error)
            }
        }
    };
    staging.fetch_sub(size, Ordering::SeqCst);
    copied
}

#[cfg(not(unix))]
fn stage(_: PathBuf, _: PlaceId, _: &str, _: &Path, _: &str, _: &AtomicU64) -> Result<(PathBuf, Manifest, u64), String> {
    Err("Wi-Fi Transfer runs on Gizlet OS, Linux and macOS".into())
}

impl TransferUi {
    pub fn open(&self) -> bool {
        self.link.is_some()
    }

    /// Whether the TF2 card the browser sees is mounted.
    pub fn tf2_present(&self) -> bool {
        #[cfg(unix)]
        return self.tf2.as_ref().is_some_and(|root| Place::new(PlaceId::Tf2, root.clone()).present());
        #[cfg(not(unix))]
        false
    }

    /// Starts the service for `profile`'s home folder; `prefix` is the data root.
    pub fn start(&mut self, device: &str, profile: &str, home: PathBuf, prefix: PathBuf, now: f64) {
        let (home, tf2) = gizlet_launcher::files::link::places(home, &prefix);
        let hello = Hello { device: device.to_string(), profile: profile.to_string(), home: home.clone(), tf2: tf2.clone() };
        // Copies a page closed before it could ask about them.
        let _ = std::fs::remove_dir_all(staging_dir(&prefix));
        self.generation += 1;
        self.prefix = prefix;
        self.home = home;
        self.tf2 = tf2;
        self.ready = None;
        self.clients.clear();
        self.moving.clear();
        self.phase = Phase::Starting;
        self.last_activity = now;
        self.link = Some(Link::start(hello));
        self.hold_awake();
    }

    /// Stops the service: its input closes, it deletes unfinished uploads and exits.
    /// An install already running finishes on its own.
    pub fn stop(&mut self) {
        self.generation += 1;
        self.link = None;
        self.lease = None;
        self.ready = None;
        self.clients.clear();
        self.moving.clear();
        self.installing = None;
        for pending in self.pending.drain(..) {
            let _ = std::fs::remove_file(&pending.file);
        }
        self.phase = Phase::Offline;
    }

    /// X: every browser is signed out, and the code and key change.
    pub fn reset(&mut self) {
        if let Some(link) = &self.link {
            link.send(&ToServer::Reset(true));
        }
        self.clients.clear();
    }

    /// The device stays lit and awake while the page is open; the power key still sleeps it.
    fn hold_awake(&mut self) {
        if !cfg!(feature = "gizlet-os") || self.lease.is_some() {
            return;
        }
        #[cfg(unix)]
        {
            use std::io::Write;
            if let Ok(mut stream) = Lease::connect("/run/gizlet/power.sock") {
                if stream.write_all(b"awake\n").is_ok() {
                    self.lease = Some(stream);
                }
            }
        }
    }

    /// Someone used the page on the handheld.
    pub fn touched(&mut self, now: f64) {
        self.last_activity = now;
    }

    /// Whether nothing happened for [`IDLE_SECONDS`]. Stalled transfers are
    /// dropped after [`STALLED_SECONDS`], so a browser that went away mid-upload does not keep it open.
    pub fn idle(&self, now: f64) -> bool {
        matches!(self.phase, Phase::Running | Phase::Starting) && self.moving.is_empty() && self.pending.is_empty() && self.installing.is_none()
            && now - self.last_activity >= IDLE_SECONDS
    }

    /// Takes in what the service said and what workers finished. Returns
    /// whether anything changed, and an install that finished.
    pub fn poll(&mut self, now: f64) -> (bool, Option<Installed>) {
        let mut changed = false;
        let events = self.link.as_ref().map(Link::events).unwrap_or_default();
        for event in events {
            changed = true;
            match event {
                LinkEvent::Message(message) => self.on_message(message, now),
                LinkEvent::Exited(reason) => {
                    self.link = None;
                    self.lease = None;
                    self.phase = Phase::Failed(reason);
                }
            }
        }
        let before = self.moving.len();
        self.moving.retain(|moving| now - moving.seen < STALLED_SECONDS);
        changed |= self.moving.len() != before;
        while let Ok(staged) = self.staged.1.try_recv() {
            changed = true;
            self.take_staged(staged);
        }
        let mut finished = None;
        if let Some((pending, rx)) = &self.installing {
            if let Ok(result) = rx.try_recv() {
                let name = pending.manifest.name.clone();
                let (state, message, said) = match result {
                    Ok(Kind::Service) => (InstallPhase::Done, None, Installed::Service(name)),
                    Ok(_) => (InstallPhase::Done, None, Installed::App(name)),
                    Err(error) => (InstallPhase::Rejected, Some(error.clone()), Installed::Failed(error)),
                };
                self.answer(&pending.request.id.clone(), state, message);
                self.installing = None;
                self.last_activity = now;
                finished = Some(said);
                changed = true;
            }
        }
        (changed, finished)
    }

    fn take_staged(&mut self, staged: Staged) {
        let Staged { generation, request, result } = staged;
        if generation != self.generation {
            if let Ok((file, _, _)) = result {
                let _ = std::fs::remove_file(file);
            }
            return;
        }
        match result {
            Ok((file, manifest, size)) => {
                let agent = self.clients.iter().find(|c| c.id == request.client).map(|c| c.agent.clone()).unwrap_or_default();
                self.pending.push_back(Pending { request, file, manifest, size, agent });
            }
            Err(message) => {
                eprintln!("Wi-Fi Transfer: {}: {message}", request.path);
                self.answer(&request.id, InstallPhase::Rejected, Some(message));
            }
        }
    }

    fn on_message(&mut self, message: FromServer, now: f64) {
        if !matches!(message, FromServer::Ready(_)) {
            self.last_activity = now;
        }
        match message {
            FromServer::Ready(ready) => {
                self.phase = Phase::Running;
                self.ready = Some(ready);
            }
            FromServer::Clients(clients) => self.clients = clients,
            FromServer::Transfer(transfer) => match self.moving.iter_mut().find(|m| m.transfer.id == transfer.id) {
                Some(moving) => {
                    let (at, done) = moving.last;
                    let dt = now - at;
                    if dt >= 0.2 {
                        let rate = transfer.done.saturating_sub(done) as f64 / dt;
                        moving.speed = if moving.speed > 0.0 { moving.speed * 0.6 + rate * 0.4 } else { rate };
                        moving.last = (now, transfer.done);
                    }
                    moving.transfer = transfer;
                    moving.seen = now;
                }
                None => self.moving.push(Moving { last: (now, transfer.done), transfer, speed: 0.0, seen: now }),
            },
            FromServer::TransferEnd(id) => self.moving.retain(|m| m.transfer.id != id),
            FromServer::Received(received) => {
                self.received.push_front(received);
                self.received.truncate(RECENT);
            }
            FromServer::Install(request) => self.asked(request),
            FromServer::Activity => {}
        }
    }

    fn answer(&self, id: &str, state: InstallPhase, message: Option<String>) {
        if let Some(link) = &self.link {
            link.send(&ToServer::Install(InstallState { id: id.to_string(), state, message }));
        }
    }

    /// The place's root on this side, where the Launcher reads packages from.
    fn place(&self, id: PlaceId) -> Option<PathBuf> {
        match id {
            PlaceId::Home => Some(self.home.clone()),
            PlaceId::Tf2 => self.tf2.clone(),
        }
    }

    /// A browser asks to install a package: a worker copies it out of the
    /// browsers' reach, through the same checks as the service makes, and
    /// the copy's manifest is shown for A or B.
    fn asked(&mut self, request: InstallRequest) {
        let Some(root) = self.place(request.place) else {
            self.answer(&request.id, InstallPhase::Rejected, Some("that place is not there".into()));
            return;
        };
        let (tx, generation, dir, staging) = (self.staged.0.clone(), self.generation, staging_dir(&self.prefix), self.staging.clone());
        std::thread::spawn(move || {
            let name = format!("{generation}-{}.gzl", request.id);
            let result = stage(root, request.place, &request.path, &dir, &name, &staging);
            let _ = tx.send(Staged { generation, request, result });
        });
    }

    /// The install waiting for an answer on screen.
    pub fn asking(&self) -> Option<&Pending> {
        if self.installing.is_some() { None } else { self.pending.front() }
    }

    /// A on the install question: installs the copy as `gizlet install` does, then deletes it.
    pub fn accept(&mut self, prefix: PathBuf) {
        if self.installing.is_some() {
            return;
        }
        let Some(pending) = self.pending.pop_front() else { return };
        self.answer(&pending.request.id, InstallPhase::Installing, None);
        let (tx, rx) = mpsc::channel();
        let file = pending.file.clone();
        std::thread::spawn(move || {
            let library = Library::new(prefix);
            let result = Store::new(&library).install_file(&library, &file).map(|app| app.manifest.kind()).map_err(|e| e.to_string());
            let _ = std::fs::remove_file(&file);
            let _ = tx.send(result);
        });
        self.installing = Some((pending, rx));
    }

    /// B on the install question.
    pub fn decline(&mut self) {
        if let Some(pending) = self.pending.pop_front() {
            let _ = std::fs::remove_file(&pending.file);
            self.answer(&pending.request.id, InstallPhase::Declined, None);
        }
    }

    /// The transfer to show: the one that moved last.
    pub fn current(&self) -> Option<&Moving> {
        self.moving.iter().max_by(|a, b| a.last.0.total_cmp(&b.last.0))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use gizlet_launcher::files::Direction;

    fn transfer(id: &str, done: u64) -> Transfer {
        Transfer { id: id.into(), dir: Direction::Up, place: PlaceId::Tf2, path: "roms/psp/a.iso".into(), done, total: 100 << 20, client: 1 }
    }

    /// A stored zip holding `files`.
    fn zip(files: &[(&str, &[u8])]) -> Vec<u8> {
        let (mut out, mut central) = (Vec::new(), Vec::new());
        for (name, data) in files {
            let mut crc = flate2::Crc::new();
            crc.update(data);
            let offset = out.len() as u32;
            let mut common = Vec::new();
            common.extend_from_slice(&20u16.to_le_bytes());
            common.extend_from_slice(&[0; 8]);
            common.extend_from_slice(&crc.sum().to_le_bytes());
            common.extend_from_slice(&(data.len() as u32).to_le_bytes());
            common.extend_from_slice(&(data.len() as u32).to_le_bytes());
            common.extend_from_slice(&(name.len() as u16).to_le_bytes());
            common.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            out.extend_from_slice(&common);
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(data);
            central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            central.extend_from_slice(&0x0314u16.to_le_bytes());
            central.extend_from_slice(&common);
            // Comment length, disk and internal attributes, then the Unix mode.
            central.extend_from_slice(&[0; 6]);
            central.extend_from_slice(&(0o100644u32 << 16).to_le_bytes());
            central.extend_from_slice(&offset.to_le_bytes());
            central.extend_from_slice(name.as_bytes());
        }
        let start = out.len() as u32;
        out.extend_from_slice(&central);
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&(files.len() as u16).to_le_bytes());
        out.extend_from_slice(&(files.len() as u16).to_le_bytes());
        out.extend_from_slice(&(central.len() as u32).to_le_bytes());
        out.extend_from_slice(&start.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    fn settle(ui: &mut TransferUi) {
        for _ in 0..200 {
            ui.poll(0.0);
            if !ui.pending.is_empty() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    #[test]
    fn follows_transfers_and_closes_only_when_nothing_happens() {
        let mut ui = TransferUi::default();
        ui.on_message(FromServer::Transfer(transfer("u1", 0)), 1.0);
        ui.on_message(FromServer::Transfer(transfer("u1", 10 << 20)), 3.0);
        let moving = ui.current().unwrap();
        assert_eq!(moving.transfer.done, 10 << 20);
        assert!((moving.speed - (5 << 20) as f64).abs() < 1.0, "5 MiB/s, not {}", moving.speed);
        ui.on_message(FromServer::TransferEnd("u1".into()), 4.0);
        assert!(ui.current().is_none());
        for i in 0..7 {
            ui.on_message(FromServer::Received(Received { place: PlaceId::Home, path: format!("{i}.mp3"), size: 1 }), 5.0);
        }
        assert_eq!(ui.received.len(), RECENT);
        assert_eq!(ui.received[0].path, "6.mp3");
        // Ready lines alone are not anyone using the page.
        ui.last_activity = 0.0;
        ui.on_message(FromServer::Ready(Ready { urls: vec![], local: None, code: "1".into(), key: "k".into() }), 700.0);
        assert_eq!(ui.last_activity, 0.0);
        ui.on_message(FromServer::Activity, 700.0);
        assert_eq!(ui.last_activity, 700.0);
    }

    #[test]
    fn an_upload_its_browser_left_does_not_keep_the_page_open() {
        let mut ui = TransferUi { phase: Phase::Running, ..TransferUi::default() };
        ui.on_message(FromServer::Transfer(transfer("u1", 1 << 20)), 10.0);
        ui.poll(10.0 + STALLED_SECONDS - 1.0);
        assert_eq!(ui.moving.len(), 1, "still moving a moment ago");
        assert!(!ui.idle(10.0 + IDLE_SECONDS));
        ui.poll(10.0 + STALLED_SECONDS + 1.0);
        assert!(ui.moving.is_empty());
        assert!(ui.idle(10.0 + IDLE_SECONDS), "ten minutes after the browser's last chunk");
    }

    #[test]
    fn cellular_alone_is_not_online() {
        let link = |kind| NetLink { name: "x".into(), kind, addresses: vec!["10.0.0.2".parse().unwrap()], connection: 0 };
        assert!(online(&[link(LinkKind::Wifi)]));
        assert!(online(&[link(LinkKind::Ethernet)]));
        assert!(!online(&[link(LinkKind::Cellular)]));
        assert!(!online(&[]) || !gizlet_launcher::network::SUPPORTED);
    }

    #[test]
    fn the_question_and_the_install_use_a_copy_the_browser_cannot_change() {
        let dir = std::env::temp_dir().join(format!("gizlet-transfer-stage-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let home = dir.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let manifest = br#"{"schema":1,"id":"io.gizlet.test","name":"Test","version":"1.0.0","tier":"lite","target":"aarch64-unknown-linux-gnu","entry":"bin/t"}"#;
        let package = zip(&[("manifest.json", manifest), ("bin/t", b"#!/bin/sh\n")]);
        std::fs::write(home.join("t.gzl"), &package).unwrap();
        let mut ui = TransferUi { home: home.clone(), prefix: dir.clone(), ..TransferUi::default() };
        ui.asked(InstallRequest { id: "i1".into(), place: PlaceId::Home, path: "t.gzl".into(), client: 1 });
        settle(&mut ui);
        let pending = ui.asking().expect("the question");
        assert_eq!((pending.manifest.name.as_str(), pending.size), ("Test", package.len() as u64));
        assert!(pending.file.starts_with(staging_dir(&dir)));
        // The browser swaps the file while the question is on screen: the copy stays what was asked about.
        std::fs::write(home.join("t.gzl"), b"something else").unwrap();
        assert_eq!(std::fs::read(&pending.file).unwrap(), package);
        let file = pending.file.clone();
        ui.decline();
        assert!(!file.exists(), "B deletes the copy");
        // A package that would eat into the system's reserve is refused before it is copied.
        ui.staging.store(u64::MAX / 4, Ordering::SeqCst);
        ui.asked(InstallRequest { id: "i2".into(), place: PlaceId::Home, path: "t.gzl".into(), client: 1 });
        std::thread::sleep(std::time::Duration::from_millis(200));
        ui.poll(0.0);
        assert!(ui.pending.is_empty());
        assert_eq!(std::fs::read_dir(staging_dir(&dir)).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_package_outside_its_place_or_through_a_link_is_refused_here_too() {
        let dir = std::env::temp_dir().join(format!("gizlet-transfer-ui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("home")).unwrap();
        std::os::unix::fs::symlink("/etc", dir.join("home/etc")).unwrap();
        std::fs::write(dir.join("home/bad.gzl"), "not a zip").unwrap();
        let mut ui = TransferUi { home: dir.join("home"), prefix: dir.clone(), ..TransferUi::default() };
        ui.asked(InstallRequest { id: "i1".into(), place: PlaceId::Home, path: "etc/x.gzl".into(), client: 1 });
        ui.asked(InstallRequest { id: "i2".into(), place: PlaceId::Tf2, path: "a.gzl".into(), client: 1 });
        ui.asked(InstallRequest { id: "i3".into(), place: PlaceId::Home, path: "bad.gzl".into(), client: 1 });
        std::thread::sleep(std::time::Duration::from_millis(300));
        ui.poll(0.0);
        assert!(ui.pending.is_empty());
        let staged: Vec<_> = std::fs::read_dir(staging_dir(&dir)).map(|d| d.collect()).unwrap_or_default();
        assert!(staged.is_empty(), "no copy is left of a package refused");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_copy_finished_after_the_page_closed_is_thrown_away() {
        let dir = std::env::temp_dir().join(format!("gizlet-transfer-late-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("late.gzl");
        std::fs::write(&file, "x").unwrap();
        let mut ui = TransferUi::default();
        let request = InstallRequest { id: "i1".into(), place: PlaceId::Home, path: "a.gzl".into(), client: 1 };
        let manifest = Manifest::parse(r#"{"id":"io.gizlet.t","name":"T","version":"1","tier":"lite","target":"aarch64-unknown-linux-gnu","entry":"t"}"#).unwrap();
        ui.stop();
        ui.take_staged(Staged { generation: 0, request, result: Ok((file.clone(), manifest, 1)) });
        assert!(ui.pending.is_empty() && !file.exists());
        let _ = std::fs::remove_dir_all(dir);
    }
}
