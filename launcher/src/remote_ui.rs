//! Settings → Remote Connection's Wi-Fi Access, as the Launcher shows and
//! switches it. The service itself is `gizlet remote serve`
//! (`gizlet_launcher::remote`): the Launcher turns it on and off, reads where
//! it listens and who is connected, disconnects a client, and tells what the
//! page installed or removed and who connected.

use gizlet_launcher::remote::{self, lan::ClientInfo, Notice, Status};
use gizlet_launcher::wifi_access::RemoteSettings;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::time::SystemTime;

#[cfg(unix)]
type FileStamp = (u64, SystemTime, u64);
#[cfg(not(unix))]
type FileStamp = (SystemTime, u64);

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let m = std::fs::metadata(path).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some((m.ino(), m.modified().ok()?, m.len()))
    }
    #[cfg(not(unix))]
    {
        Some((m.modified().ok()?, m.len()))
    }
}

/// How often the Launcher looks at whether the service runs.
const CHECK_SECONDS: f64 = 1.5;
/// How often it starts the service again while it should run and does not:
/// signed in again after a session that looked expired, or after a failure.
const RETRY_SECONDS: f64 = 30.0;

pub struct RemoteUi {
    prefix: PathBuf,
    /// The saved switch.
    pub enabled: bool,
    /// Browser Access, as saved.
    pub browsers: bool,
    /// The switch being changed, until the system has done it.
    pub switching: Option<bool>,
    /// The running service, if one runs.
    pub status: Option<Status>,
    /// The QR code of the first address fills the screen.
    pub qr: bool,
    /// The computers and browsers connected now, most recently used first.
    pub clients: Vec<ClientInfo>,
    checked: f64,
    work: Option<Receiver<Result<(), String>>>,
    /// The last notice told, so one written before the Launcher started is not.
    notice: Option<u64>,
    /// On a computer, the service the Launcher runs itself.
    child: Option<std::process::Child>,
    /// A page it did not start is being stopped.
    stopping: bool,
    /// When it last started the service again under systemd.
    retried: f64,
    /// Cached file stamps so unchanged JSON files are not re-read every 1.5 s.
    settings_stamp: Option<FileStamp>,
    notice_stamp: Option<FileStamp>,
    clients_stamp: Option<FileStamp>,
}

/// What [`RemoteUi::poll`] found.
#[derive(Default)]
pub struct Polled {
    pub changed: bool,
    pub failure: Option<String>,
    pub notice: Option<Notice>,
}

impl RemoteUi {
    pub fn new(prefix: PathBuf) -> RemoteUi {
        let settings_stamp = file_stamp(&RemoteSettings::path(&prefix));
        let saved = if settings_stamp.is_some() { RemoteSettings::load(&prefix) } else { RemoteSettings::default() };
        let notice_stamp = file_stamp(&Notice::path(&prefix));
        let notice = if notice_stamp.is_some() { Notice::read(&prefix).map(|n| n.seq) } else { None };
        RemoteUi {
            enabled: saved.enabled,
            browsers: saved.browsers,
            status: Status::read(&prefix),
            notice,
            prefix,
            switching: None,
            qr: false,
            clients: Vec::new(),
            checked: f64::NEG_INFINITY,
            work: None,
            child: None,
            stopping: false,
            retried: 0.0,
            settings_stamp,
            notice_stamp,
            clients_stamp: None,
        }
    }

    /// The switch as it shows: the one being set, else the saved one.
    pub fn on(&self) -> bool {
        self.switching.unwrap_or(self.enabled)
    }

    pub fn running(&self) -> bool {
        self.status.is_some()
    }

    pub fn busy(&self) -> bool {
        self.switching.is_some() || (self.enabled && self.status.is_none())
    }

    /// Turns the page on or off. Under systemd the unit starts or stops on
    /// a worker; on a computer the Launcher runs the service itself.
    pub fn set(&mut self, on: bool) {
        if self.work.is_some() {
            return;
        }
        self.switching = Some(on);
        let prefix = self.prefix.clone();
        let (tx, rx) = mpsc::channel();
        if cfg!(feature = "gizlet-os") {
            std::thread::spawn(move || {
                let _ = tx.send(remote::set_enabled(&prefix, on));
            });
        } else {
            let saved = RemoteSettings { enabled: on, ..RemoteSettings::load(&prefix) }.save(&prefix).map_err(|e| e.to_string());
            if !on {
                self.stop_child();
            }
            let _ = tx.send(saved);
        }
        self.work = Some(rx);
        self.checked = f64::NEG_INFINITY;
    }

    /// Takes in what the worker did, and looks again at the service and notices.
    pub fn poll(&mut self, now: f64) -> Polled {
        let mut polled = Polled::default();
        if let Some(result) = self.work.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.work = None;
            polled.changed = true;
            if let Err(error) = result {
                polled.failure = Some(error);
            }
            self.settings_stamp = file_stamp(&RemoteSettings::path(&self.prefix));
            let saved = if self.settings_stamp.is_some() { RemoteSettings::load(&self.prefix) } else { RemoteSettings::default() };
            (self.enabled, self.browsers) = (saved.enabled, saved.browsers);
            self.switching = None;
        }
        if now - self.checked < CHECK_SECONDS {
            return polled;
        }
        self.checked = now;
        // `gizlet remote on|off` may have changed the switches meanwhile; only re-read when file stamp changes.
        if self.work.is_none() {
            let stamp = file_stamp(&RemoteSettings::path(&self.prefix));
            if stamp != self.settings_stamp {
                self.settings_stamp = stamp;
                let saved = if stamp.is_some() { RemoteSettings::load(&self.prefix) } else { RemoteSettings::default() };
                if saved.enabled != self.enabled || saved.browsers != self.browsers {
                    (self.enabled, self.browsers) = (saved.enabled, saved.browsers);
                    polled.changed = true;
                }
            }
        }
        let status = Status::read(&self.prefix);
        if !cfg!(feature = "gizlet-os") {
            if !self.enabled {
                self.stop_child();
                // One a Launcher before this one started, still running: stopped through its status.
                if status.is_some() && !self.stopping {
                    self.stopping = true;
                    let prefix = self.prefix.clone();
                    std::thread::spawn(move || remote::stop_local(&prefix));
                }
            } else {
                self.stopping = false;
            }
            self.mind_child(status.is_some());
        }
        let final_status = if !cfg!(feature = "gizlet-os") && !self.enabled { None } else { status };
        if final_status != self.status {
            self.status = final_status;
            polled.changed = true;
        }
        // Under systemd nothing else tries again: the session may have come back since the boot.
        if cfg!(feature = "gizlet-os") && self.should_start(now) {
            self.retried = now;
            let prefix = self.prefix.clone();
            std::thread::spawn(move || {
                if let Err(error) = remote::ensure_running(&prefix) {
                    eprintln!("Gizlet launcher: cannot start Remote Connection: {error}");
                }
            });
        }
        if self.status.is_some() {
            let clients_stamp = file_stamp(&remote::clients_path(&self.prefix));
            if clients_stamp != self.clients_stamp {
                self.clients_stamp = clients_stamp;
                let clients = if clients_stamp.is_some() { remote::clients(&self.prefix) } else { Vec::new() };
                if clients != self.clients {
                    self.clients = clients;
                    polled.changed = true;
                }
            }
        } else if !self.clients.is_empty() || self.clients_stamp.is_some() {
            self.clients.clear();
            self.clients_stamp = None;
            polled.changed = true;
        }
        let notice_stamp = file_stamp(&Notice::path(&self.prefix));
        if notice_stamp != self.notice_stamp {
            self.notice_stamp = notice_stamp;
            if let Some(notice) = notice_stamp.and_then(|_| Notice::read(&self.prefix)) {
                if self.notice != Some(notice.seq) {
                    self.notice = Some(notice.seq);
                    polled.notice = Some(notice);
                }
            }
        }
        polled
    }

    /// Whether the service should run and does not, and the last try is a while ago.
    fn should_start(&self, now: f64) -> bool {
        self.enabled && self.switching.is_none() && self.work.is_none() && self.status.is_none() && now - self.retried >= RETRY_SECONDS && gizlet_launcher::account::signed_in(&self.prefix)
    }

    /// On a computer: runs this program's `remote serve` while the switch is on.
    fn mind_child(&mut self, status_running: bool) {
        if let Some(child) = &mut self.child {
            if !matches!(child.try_wait(), Ok(None)) {
                self.child = None;
            }
        }
        if !self.enabled || self.child.is_some() || status_running || !gizlet_launcher::account::signed_in(&self.prefix) {
            return;
        }
        let Ok(exe) = std::env::current_exe() else { return };
        // Tests run from a harness that is neither program.
        let name = exe.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if !name.starts_with("gizlet-launcher") && !name.starts_with("gizlet-cli") {
            return;
        }
        let mut cmd = std::process::Command::new(exe);
        cmd.args(["remote", "serve"]).env("GIZLET_PREFIX", &self.prefix);
        gizlet_launcher::process::isolate_fds(&mut cmd);
        match cmd.spawn() {
            Ok(child) => self.child = Some(child),
            Err(error) => eprintln!("Gizlet launcher: cannot start Remote Connection: {error}"),
        }
    }

    /// Asks the page this Launcher runs to stop, and reaps it on a worker:
    /// it may first finish an install, which must not hold up the screen.
    fn stop_child(&mut self) {
        if let Some(mut child) = self.child.take() {
            #[cfg(unix)]
            unsafe {
                libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
            }
            #[cfg(not(unix))]
            let _ = child.kill();
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
        self.status = None;
    }

    /// Switches Browser Access; the service follows within two seconds.
    pub fn set_browsers(&mut self, on: bool) -> Result<(), String> {
        remote::set_browsers(&self.prefix, on)?;
        self.browsers = on;
        Ok(())
    }

    /// Ends a client's session; it is gone from the list at once, and from
    /// the service within a few seconds.
    pub fn disconnect(&mut self, id: &str) -> Result<(), String> {
        remote::disconnect(&self.prefix, id)?;
        self.clients.retain(|c| c.id != id);
        Ok(())
    }

    /// The addresses to show, from the device's address and name.
    pub fn addresses(&self, ip: Option<&str>, local_name: Option<&str>) -> Vec<String> {
        let Some(status) = &self.status else { return Vec::new() };
        let mut out = Vec::new();
        if let Some(ip) = ip {
            out.push(status.url(ip));
            if let Some(name) = local_name.filter(|n| !n.is_empty()) {
                out.push(status.url(&format!("{}.local", name.to_ascii_lowercase())));
            }
        }
        out
    }
}

impl Drop for RemoteUi {
    fn drop(&mut self) {
        self.stop_child();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg_attr(feature = "gizlet-os", ignore = "a computer's Launcher runs the service itself; on Gizlet OS systemd does")]
    fn the_switch_is_saved_and_a_status_shows_its_addresses() {
        let prefix = std::env::temp_dir().join(format!("gizlet-remote-ui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&prefix);
        let mut ui = RemoteUi::new(prefix.clone());
        assert!(!ui.on() && !ui.running());
        ui.set(true);
        assert_eq!(ui.switching, Some(true));
        assert!(ui.on());
        let polled = ui.poll(10.0);
        assert!(polled.changed && polled.failure.is_none());
        assert!(ui.enabled && ui.switching.is_none());
        assert!(RemoteSettings::load(&prefix).enabled);
        ui.status = Some(Status { port: 80, tls_port: Some(443), pid: 1 });
        assert_eq!(ui.addresses(Some("192.168.1.23"), Some("Gizlet-A1B2")), ["http://192.168.1.23", "http://gizlet-a1b2.local"]);
        assert!(ui.addresses(None, Some("gizlet")).is_empty(), "no address until a network connects");
        assert_eq!(ui.addresses(Some("2001:db8::23"), None), ["http://[2001:db8::23]"], "an IPv6-only network");
        // `gizlet remote off` from a shell: the Launcher follows the saved switch.
        RemoteSettings { enabled: false, browsers: false }.save(&prefix).unwrap();
        assert!(ui.poll(20.0).changed);
        assert!(!ui.on() && ui.status.is_none());
        let _ = std::fs::remove_dir_all(&prefix);
    }

    #[cfg(unix)]
    #[test]
    #[cfg_attr(feature = "gizlet-os", ignore = "a computer's Launcher runs the service itself; on Gizlet OS systemd does")]
    fn off_stops_a_page_an_earlier_launcher_left_running() {
        let prefix = std::env::temp_dir().join(format!("gizlet-remote-orphan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&prefix);
        std::fs::create_dir_all(gizlet_launcher::paths::run_dir(&prefix)).unwrap();
        // A page the Launcher that crashed started: only its status says it runs.
        let mut page = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        std::fs::write(Status::path(&prefix), format!(r#"{{"port":8080,"pid":{}}}"#, page.id())).unwrap();
        RemoteSettings { enabled: false, browsers: false }.save(&prefix).unwrap();
        let mut ui = RemoteUi::new(prefix.clone());
        ui.poll(10.0);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while page.try_wait().unwrap().is_none() {
            assert!(std::time::Instant::now() < deadline, "the page still runs");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let _ = std::fs::remove_dir_all(&prefix);
    }

    #[test]
    fn the_service_is_started_again_once_the_account_is_good() {
        let prefix = std::env::temp_dir().join(format!("gizlet-remote-retry-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&prefix);
        RemoteSettings { enabled: true, browsers: false }.save(&prefix).unwrap();
        let mut ui = RemoteUi::new(prefix.clone());
        assert!(!ui.should_start(40.0), "signed out, as a session that looked expired at boot");
        // The account check found the session good: signed in again.
        let store = prefix.join("device/store");
        std::fs::create_dir_all(&store).unwrap();
        std::fs::write(store.join("session"), "authorization: Bearer s\n").unwrap();
        std::fs::write(store.join("account.json"), r#"{"origin":"https://gizlet.io","name":"Mae","email":"","user_id":"u1"}"#).unwrap();
        assert!(!ui.should_start(10.0), "not before a while after the Launcher started it");
        assert!(ui.should_start(40.0));
        ui.retried = 40.0;
        assert!(!ui.should_start(60.0) && ui.should_start(70.0), "every 30 seconds");
        ui.status = Some(Status { port: 80, tls_port: Some(443), pid: 1 });
        assert!(!ui.should_start(200.0), "it runs");
        ui.status = None;
        ui.enabled = false;
        assert!(!ui.should_start(200.0), "switched off");
        let _ = std::fs::remove_dir_all(&prefix);
    }

    #[test]
    #[cfg_attr(feature = "gizlet-os", ignore = "Gizlet OS keeps notices in the device's /run/gizlet")]
    fn a_notice_written_before_the_launcher_started_is_not_told() {
        let prefix = std::env::temp_dir().join(format!("gizlet-remote-notice-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&prefix);
        std::fs::create_dir_all(gizlet_launcher::paths::run_dir(&prefix)).unwrap();
        std::fs::write(Notice::path(&prefix), br#"{"seq":1,"event":"installed","name":"Old"}"#).unwrap();
        let mut ui = RemoteUi::new(prefix.clone());
        assert!(ui.poll(10.0).notice.is_none());
        std::fs::write(Notice::path(&prefix), br#"{"seq":2,"event":"updated","name":"Overeaten"}"#).unwrap();
        assert_eq!(ui.poll(20.0).notice.map(|n| n.name), Some("Overeaten".to_string()));
        assert!(ui.poll(30.0).notice.is_none(), "told once");
        let _ = std::fs::remove_dir_all(&prefix);
    }
}
