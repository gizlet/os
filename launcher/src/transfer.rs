//! Wi-Fi Transfer's page: starts the service while the page is open, follows
//! what it reports, keeps the handheld awake, closes itself after ten idle
//! minutes, and asks before installing a `.gzl` a browser sent.

use gizlet_launcher::apps::{self, Kind, Library, Manifest};
use gizlet_launcher::files::fs::{self, Place, PlaceId};
use gizlet_launcher::files::{Client, FromServer, Hello, InstallPhase, InstallRequest, InstallState, Link, LinkEvent, Ready, Received, ToServer, Transfer};
use gizlet_launcher::network::{Kind as LinkKind, Link as NetLink};
use gizlet_launcher::store::Store;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};

/// The page closes after this long with no request, transfer or install.
pub const IDLE_SECONDS: f64 = 600.0;
/// The uploads the page lists as received.
const RECENT: usize = 5;

/// A transfer in progress, with its speed.
#[derive(Clone, Debug)]
pub struct Moving {
    pub transfer: Transfer,
    /// Bytes a second, smoothed.
    pub speed: f64,
    last: (f64, u64),
}

/// A `.gzl` a browser asked the handheld to install, waiting for A or B.
pub struct Pending {
    pub request: InstallRequest,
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
    lease: Option<std::os::unix::net::UnixStream>,
    last_activity: f64,
    home: PathBuf,
    tf2: Option<PathBuf>,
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

impl TransferUi {
    pub fn open(&self) -> bool {
        self.link.is_some()
    }

    /// Starts the service for `profile`'s home folder.
    pub fn start(&mut self, device: &str, profile: &str, home: PathBuf, now: f64) {
        let (home, tf2) = gizlet_launcher::files::link::places(home);
        let hello = Hello { device: device.to_string(), profile: profile.to_string(), home: home.clone(), tf2: tf2.clone() };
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
    pub fn stop(&mut self) {
        self.link = None;
        self.lease = None;
        self.ready = None;
        self.clients.clear();
        self.moving.clear();
        for pending in self.pending.drain(..) {
            drop(pending);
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
        use std::io::Write;
        if let Ok(mut stream) = std::os::unix::net::UnixStream::connect("/run/gizlet/power.sock") {
            if stream.write_all(b"awake\n").is_ok() {
                self.lease = Some(stream);
            }
        }
    }

    /// Someone used the page on the handheld.
    pub fn touched(&mut self, now: f64) {
        self.last_activity = now;
    }

    /// Whether nothing happened for [`IDLE_SECONDS`].
    pub fn idle(&self, now: f64) -> bool {
        matches!(self.phase, Phase::Running | Phase::Starting) && self.moving.is_empty() && self.pending.is_empty() && self.installing.is_none()
            && now - self.last_activity >= IDLE_SECONDS
    }

    /// Takes in what the service said. Returns whether anything changed, and
    /// an install that finished.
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
                }
                None => self.moving.push(Moving { last: (now, transfer.done), transfer, speed: 0.0 }),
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

    /// The place's root on this side, where the Launcher checks and installs from.
    fn place(&self, id: PlaceId) -> Option<Place> {
        match id {
            PlaceId::Home => Some(Place::new(id, self.home.clone())),
            PlaceId::Tf2 => self.tf2.clone().map(|root| Place::new(id, root)),
        }
    }

    /// A browser asks to install a package: checked again here, then shown for A or B.
    fn asked(&mut self, request: InstallRequest) {
        let checked = (|| {
            let place = self.place(request.place).ok_or("that place is not there")?;
            let parts = fs::split(&request.path).map_err(|e| e.message().to_string())?;
            let (_, stat) = place.open_file(&parts).map_err(|e| e.message().to_string())?;
            let file = place.root.join(&request.path);
            let manifest = apps::package_manifest(&file)?;
            Ok::<_, String>((file, manifest, stat.size))
        })();
        match checked {
            Ok((file, manifest, size)) => {
                let agent = self.clients.iter().find(|c| c.id == request.client).map(|c| c.agent.clone()).unwrap_or_default();
                self.pending.push_back(Pending { request, file, manifest, size, agent });
            }
            Err(message) => self.answer(&request.id, InstallPhase::Rejected, Some(message)),
        }
    }

    /// The install waiting for an answer on screen.
    pub fn asking(&self) -> Option<&Pending> {
        if self.installing.is_some() { None } else { self.pending.front() }
    }

    /// A on the install question: installs it as `gizlet install` does.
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
            let _ = tx.send(result);
        });
        self.installing = Some((pending, rx));
    }

    /// B on the install question.
    pub fn decline(&mut self) {
        if let Some(pending) = self.pending.pop_front() {
            self.answer(&pending.request.id, InstallPhase::Declined, None);
        }
    }

    /// The transfer to show: the one that moved last.
    pub fn current(&self) -> Option<&Moving> {
        self.moving.iter().max_by(|a, b| a.last.0.total_cmp(&b.last.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gizlet_launcher::files::Direction;

    fn transfer(id: &str, done: u64) -> Transfer {
        Transfer { id: id.into(), dir: Direction::Up, place: PlaceId::Tf2, path: "roms/psp/a.iso".into(), done, total: 100 << 20, client: 1 }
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
    fn cellular_alone_is_not_online() {
        let link = |kind| NetLink { name: "x".into(), kind, addresses: vec!["10.0.0.2".parse().unwrap()], connection: 0 };
        assert!(online(&[link(LinkKind::Wifi)]));
        assert!(online(&[link(LinkKind::Ethernet)]));
        assert!(!online(&[link(LinkKind::Cellular)]));
        assert!(!online(&[]) || !gizlet_launcher::network::SUPPORTED);
    }

    #[test]
    fn a_package_outside_its_place_or_through_a_link_is_refused_here_too() {
        let dir = std::env::temp_dir().join(format!("gizlet-transfer-ui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::os::unix::fs::symlink("/etc", dir.join("etc")).unwrap();
        let mut ui = TransferUi { home: dir.clone(), ..TransferUi::default() };
        ui.asked(InstallRequest { id: "i1".into(), place: PlaceId::Home, path: "etc/x.gzl".into(), client: 1 });
        ui.asked(InstallRequest { id: "i2".into(), place: PlaceId::Tf2, path: "a.gzl".into(), client: 1 });
        std::fs::write(dir.join("bad.gzl"), "not a zip").unwrap();
        ui.asked(InstallRequest { id: "i3".into(), place: PlaceId::Home, path: "bad.gzl".into(), client: 1 });
        assert!(ui.pending.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }
}
