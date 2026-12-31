//! Settings → Virtual LAN (`Category::Nets`) state manager and background worker.
//!
//! All control-plane HTTP requests (`GET /api/v1/me/gateways`, `/apply`, `/approve`)
//! and `gizlet-lan` Unix-socket IPC calls run off the UI thread so the Launcher
//! stays responsive at 60 fps.

use gizlet_account::wifi_access::Identity;
use gizlet_account::{Device, LanGateway};
use gizlet_base::sites;
use gizlet_device::lan::{self, DaemonStatus, SavedLanGateway};
use gizlet_device::wifi_power_save::{self, Backend, LeaseReason, SystemBackend};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;

/// How often we poll `/run/gizlet/lan.sock` while Settings → Virtual LAN is open or connected.
const STATUS_POLL_ACTIVE: f64 = 2.0;
/// How often we poll when connected in the background so Network/status badges stay fresh.
const STATUS_POLL_BG: f64 = 5.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LanToast {
    Connected(String),
    Disconnected,
    CodeApplied,
    InviteAccepted(String),
    Failed(String),
}

#[derive(Default)]
pub struct LanPoll {
    pub changed: bool,
    pub toast: Option<LanToast>,
    pub wifi_ps_state: Option<wifi_power_save::State>,
}

enum OpResult {
    Gateways { epoch: u64, res: Result<Vec<LanGateway>, String> },
    Status { epoch: u64, res: Result<DaemonStatus, String> },
    Connected {
        epoch: u64,
        name: String,
        res: Result<DaemonStatus, String>,
        wifi_ps: Option<wifi_power_save::State>,
    },
    Disconnected {
        epoch: u64,
        status: DaemonStatus,
        wifi_ps: wifi_power_save::State,
    },
    CodeApplied { epoch: u64, res: Result<(), String> },
    InviteAccepted { epoch: u64, name: String, res: Result<(), String> },
}

pub struct LanUi {
    pub status: DaemonStatus,
    pub gateways: Option<Vec<LanGateway>>,
    pub loading_gateways: bool,
    pub busy: bool,
    pub busy_gateway: Option<String>,
    pub show_peers: bool,
    pub binary_available: bool,
    pub error: Option<String>,
    list_rx: Option<Receiver<OpResult>>,
    status_rx: Option<Receiver<OpResult>>,
    op_rx: Option<Receiver<OpResult>>,
    wifi_ps_rx: Option<Receiver<(u64, wifi_power_save::State)>>,
    wifi_ps_run_dir: PathBuf,
    wifi_ps_backend: Arc<dyn Backend>,
    wifi_ps_gen: Arc<AtomicU64>,
    lan_lease_held: bool,
    startup_poll_pending: bool,
    last_status_poll: f64,
    status_epoch: u64,
    auto_attempted: bool,
    gateways_fetched: bool,
    status_poll_error: bool,
    was_signed_in: bool,
    generation: u64,
    prefix: PathBuf,
}

impl LanUi {
    pub fn new(prefix: PathBuf) -> Self {
        let wifi_ps_run_dir = wifi_power_save::default_run_dir(&prefix);
        let binary_available = lan::is_available();
        let lan_lease_held =
            wifi_power_save::is_reason_active_at(&prefix, &wifi_ps_run_dir, LeaseReason::Lan);
        let startup_poll_pending =
            binary_available && (lan_lease_held || lan::socket_path().exists());
        Self {
            status: DaemonStatus::idle(),
            gateways: None,
            loading_gateways: false,
            busy: false,
            busy_gateway: None,
            show_peers: false,
            binary_available,
            error: None,
            list_rx: None,
            status_rx: None,
            op_rx: None,
            wifi_ps_rx: None,
            wifi_ps_run_dir,
            wifi_ps_backend: Arc::new(SystemBackend),
            wifi_ps_gen: Arc::new(AtomicU64::new(0)),
            lan_lease_held,
            startup_poll_pending,
            last_status_poll: -100.0,
            status_epoch: 0,
            auto_attempted: false,
            gateways_fetched: false,
            status_poll_error: false,
            was_signed_in: false,
            generation: 0,
            prefix,
        }
    }

    #[cfg(test)]
    pub fn set_wifi_ps_for_test(&mut self, run_dir: PathBuf, backend: Arc<dyn Backend>) {
        self.wifi_ps_run_dir = run_dir;
        self.wifi_ps_backend = backend;
        self.lan_lease_held = wifi_power_save::is_reason_active_at(
            &self.prefix,
            &self.wifi_ps_run_dir,
            LeaseReason::Lan,
        );
        self.startup_poll_pending =
            self.binary_available && (self.lan_lease_held || lan::socket_path().exists());
    }

    fn bump_wifi_ps_gen(&self) -> u64 {
        self.wifi_ps_gen.fetch_add(1, Ordering::AcqRel).wrapping_add(1)
    }

    fn sync_lan_lease_async(&mut self, active: bool) {
        let my_gen = self.bump_wifi_ps_gen();
        self.lan_lease_held = active;
        let prefix = self.prefix.clone();
        let run_dir = self.wifi_ps_run_dir.clone();
        let backend = self.wifi_ps_backend.clone();
        let gen = self.wifi_ps_gen.clone();
        let (tx, rx) = mpsc::channel();
        self.wifi_ps_rx = Some(rx);
        std::thread::spawn(move || {
            let st = if active {
                wifi_power_save::acquire_if_at(
                    &prefix,
                    &run_dir,
                    LeaseReason::Lan,
                    None,
                    || gen.load(Ordering::Acquire) == my_gen,
                    backend.as_ref(),
                )
            } else {
                wifi_power_save::release_if_at(
                    &prefix,
                    &run_dir,
                    LeaseReason::Lan,
                    || gen.load(Ordering::Acquire) == my_gen,
                    backend.as_ref(),
                )
            };
            if let Some(st) = st {
                let _ = tx.send((my_gen, st));
            }
        });
    }

    pub fn is_connected(&self) -> bool {
        self.status.is_connected()
    }

    pub fn is_active(&self) -> bool {
        self.status.is_active()
    }

    pub fn animating(&self) -> bool {
        self.loading_gateways || self.busy || matches!(self.status.state.as_str(), "connecting" | "reconnecting")
    }

    pub fn clear_account(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.status_epoch = self.status_epoch.wrapping_add(1);
        let my_gen = self.bump_wifi_ps_gen();
        self.gateways = None;
        self.gateways_fetched = false;
        self.loading_gateways = false;
        self.list_rx = None;
        self.busy = false;
        self.busy_gateway = None;
        self.op_rx = None;
        self.error = None;
        self.show_peers = false;
        self.auto_attempted = false;
        self.status = DaemonStatus::idle();
        self.status_poll_error = false;
        self.lan_lease_held = false;
        let prefix = self.prefix.clone();
        let run_dir = self.wifi_ps_run_dir.clone();
        let backend = self.wifi_ps_backend.clone();
        let (tx, rx) = mpsc::channel();
        self.wifi_ps_rx = Some(rx);
        std::thread::spawn(move || {
            let ps = lan::reset_account_at_with_backend(
                &prefix,
                &lan::socket_path(),
                &run_dir,
                backend.as_ref(),
            );
            let _ = tx.send((my_gen, ps));
        });
    }

    /// Triggers a refresh of `GET /api/v1/me/gateways` off the UI thread.
    pub fn refresh_gateways(&mut self) {
        if self.loading_gateways {
            return;
        }
        self.loading_gateways = true;
        self.gateways_fetched = true;
        self.error = None;
        let epoch = self.generation;
        let prefix = self.prefix.clone();
        let (tx, rx) = mpsc::channel();
        self.list_rx = Some(rx);
        std::thread::spawn(move || {
            let device = Device::new(&prefix);
            let res = device.list_gateways().map_err(|e| e.to_string());
            let _ = tx.send(OpResult::Gateways { epoch, res });
        });
    }

    /// Connects to a Gateway via `gizlet-lan` IPC and saves it for boot auto-reconnect.
    pub fn connect(&mut self, gateway_id: String, gateway_name: String, hostname: Option<String>) {
        if self.busy || !self.binary_available {
            return;
        }
        self.busy = true;
        self.busy_gateway = Some(gateway_id.clone());
        self.error = None;
        let epoch = self.generation;
        self.status_epoch = self.status_epoch.wrapping_add(1);
        let my_ps_gen = self.bump_wifi_ps_gen();
        let wifi_ps_gen = self.wifi_ps_gen.clone();
        let prefix = self.prefix.clone();
        let run_dir = self.wifi_ps_run_dir.clone();
        let backend = self.wifi_ps_backend.clone();
        let (tx, rx) = mpsc::channel();
        self.op_rx = Some(rx);
        std::thread::spawn(move || {
            let device = Device::new(&prefix);
            let Some(token) = device.session_token() else {
                let _ = tx.send(OpResult::Connected {
                    epoch,
                    name: gateway_name,
                    res: Err("not signed in".into()),
                    wifi_ps: None,
                });
                return;
            };
            let Some(mut wifi_ps) = wifi_power_save::acquire_if_at(
                &prefix,
                &run_dir,
                LeaseReason::Lan,
                Some(std::process::id()),
                || wifi_ps_gen.load(Ordering::Acquire) == my_ps_gen,
                backend.as_ref(),
            )
            .map(Some)
            else {
                return;
            };
            let site = sites::current(&prefix);
            let (api_base, fallback_api_base) = gizlet_account::gizlet_io::control_plane_origins(&site);
            let lan_key = Identity::load(&prefix).map(|id| id.key());
            let res = lan::connect(
                &gateway_id,
                &api_base,
                fallback_api_base.as_deref(),
                &token,
                hostname.as_deref(),
                lan_key.as_deref(),
            );
            // Re-verify the account session did not change or sign out while connecting so a raced
            // worker can never leave credentials or an auto-connect target behind after logout.
            match &res {
                Ok(st) => {
                    if device.session_token().as_deref() == Some(token.as_str()) {
                        let _ = SavedLanGateway {
                            gateway_id,
                            gateway_name: gateway_name.clone(),
                            auto_connect: true,
                        }
                        .save(&prefix);
                        if st.is_active() {
                            // Promote to a PID-less active LAN lease (surviving Launcher <-> game handoffs)
                            // only if no newer disconnect/sign-out superseded this attempt under the lock.
                            if let Some(promoted) = wifi_power_save::acquire_if_at(
                                &prefix,
                                &run_dir,
                                LeaseReason::Lan,
                                None,
                                || wifi_ps_gen.load(Ordering::Acquire) == my_ps_gen,
                                backend.as_ref(),
                            ) {
                                wifi_ps = Some(promoted);
                            }
                        } else {
                            wifi_ps = wifi_power_save::release_if_at(
                                &prefix,
                                &run_dir,
                                LeaseReason::Lan,
                                || wifi_ps_gen.load(Ordering::Acquire) == my_ps_gen,
                                backend.as_ref(),
                            );
                        }
                    } else {
                        let ps = lan::reset_account_at_with_backend(
                            &prefix,
                            &lan::socket_path(),
                            &run_dir,
                            backend.as_ref(),
                        );
                        let _ = tx.send(OpResult::Connected {
                            epoch,
                            name: gateway_name,
                            res: Err("signed out".into()),
                            wifi_ps: Some(ps),
                        });
                        return;
                    }
                }
                Err(_) => {
                    wifi_ps = wifi_power_save::release_if_at(
                        &prefix,
                        &run_dir,
                        LeaseReason::Lan,
                        || wifi_ps_gen.load(Ordering::Acquire) == my_ps_gen,
                        backend.as_ref(),
                    );
                }
            }
            let _ = tx.send(OpResult::Connected { epoch, name: gateway_name, res, wifi_ps });
        });
    }

    /// Disconnects from the active Gateway and clears auto-reconnect.
    ///
    /// Always proceeds even if another operation (such as a slow connect) is in flight by bumping
    /// `generation`, discarding stale replies, and tearing down the daemon unconditionally.
    pub fn disconnect(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.status_epoch = self.status_epoch.wrapping_add(1);
        self.bump_wifi_ps_gen();
        self.busy = true;
        self.busy_gateway = None;
        self.show_peers = false;
        self.error = None;
        self.lan_lease_held = false;
        let epoch = self.generation;
        let prefix = self.prefix.clone();
        let run_dir = self.wifi_ps_run_dir.clone();
        let backend = self.wifi_ps_backend.clone();
        let (tx, rx) = mpsc::channel();
        self.op_rx = Some(rx);
        std::thread::spawn(move || {
            SavedLanGateway::clear(&prefix);
            let status = lan::disconnect();
            let wifi_ps = wifi_power_save::release_at(
                &prefix,
                &run_dir,
                LeaseReason::Lan,
                backend.as_ref(),
            );
            let _ = tx.send(OpResult::Disconnected { epoch, status, wifi_ps });
        });
    }

    /// Submits an 8-character join code to apply to a friend's Gateway.
    pub fn apply_join_code(&mut self, code: String) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        let epoch = self.generation;
        let prefix = self.prefix.clone();
        let (tx, rx) = mpsc::channel();
        self.op_rx = Some(rx);
        std::thread::spawn(move || {
            let device = Device::new(&prefix);
            let res = device.apply_gateway_code(&code).map_err(|e| e.to_string());
            let _ = tx.send(OpResult::CodeApplied { epoch, res });
        });
    }

    /// Accepts a pending Gateway invitation for the signed-in user.
    pub fn accept_invite(&mut self, gateway_id: String, gateway_name: String, user_id: String) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.busy_gateway = Some(gateway_id.clone());
        self.error = None;
        let epoch = self.generation;
        let prefix = self.prefix.clone();
        let (tx, rx) = mpsc::channel();
        self.op_rx = Some(rx);
        std::thread::spawn(move || {
            let device = Device::new(&prefix);
            let res = device
                .approve_gateway_member(&gateway_id, &user_id)
                .map_err(|e| e.to_string());
            let _ = tx.send(OpResult::InviteAccepted {
                epoch,
                name: gateway_name,
                res,
            });
        });
    }

    /// Attempts a one-time boot auto-reconnect when network & account are ready.
    pub fn maybe_auto_connect(&mut self, online: bool, signed_in: bool, hostname: Option<String>) {
        if self.auto_attempted || !online || !signed_in || !self.binary_available || self.busy || self.status.is_active() {
            return;
        }
        self.auto_attempted = true;
        if let Some(saved) = SavedLanGateway::load(&self.prefix) {
            if saved.auto_connect {
                let name = if saved.gateway_name.is_empty() {
                    saved.gateway_id.clone()
                } else {
                    saved.gateway_name
                };
                self.connect(saved.gateway_id, name, hostname);
            }
        }
    }

    fn poll_status_async(&mut self, now: f64) {
        if self.status_rx.is_some() || !self.binary_available {
            return;
        }
        self.last_status_poll = now;
        let epoch = self.status_epoch;
        let (tx, rx) = mpsc::channel();
        self.status_rx = Some(rx);
        std::thread::spawn(move || {
            let _ = tx.send(OpResult::Status { epoch, res: lan::query_status() });
        });
    }

    /// Polls background workers and schedules periodic daemon status reads.
    pub fn poll(&mut self, now: f64, page_open: bool, signed_in: bool) -> LanPoll {
        let mut out = LanPoll::default();

        if self.was_signed_in && !signed_in {
            self.clear_account();
            out.changed = true;
        } else if !self.was_signed_in && signed_in {
            self.gateways_fetched = false;
        }
        self.was_signed_in = signed_in;

        if let Some(rx) = &self.list_rx {
            match rx.try_recv() {
                Ok(OpResult::Gateways { epoch, res }) => {
                    self.loading_gateways = false;
                    self.list_rx = None;
                    if epoch == self.generation {
                        match res {
                            Ok(list) => {
                                self.gateways = Some(list);
                                self.error = None;
                            }
                            Err(e) => {
                                self.error = Some(e);
                            }
                        }
                        out.changed = true;
                    }
                }
                Err(TryRecvError::Empty) => {}
                _ => {
                    self.loading_gateways = false;
                    self.list_rx = None;
                }
            }
        }

        if let Some(rx) = &self.wifi_ps_rx {
            match rx.try_recv() {
                Ok((gen, st)) => {
                    self.wifi_ps_rx = None;
                    if gen == self.wifi_ps_gen.load(Ordering::Acquire) {
                        self.lan_lease_held = st.lan_active();
                        out.wifi_ps_state = Some(st);
                        out.changed = true;
                    }
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.wifi_ps_rx = None;
                }
            }
        }

        if let Some(rx) = &self.status_rx {
            match rx.try_recv() {
                Ok(OpResult::Status { epoch, res: Ok(st) }) => {
                    self.status_rx = None;
                    if epoch == self.status_epoch {
                        self.status_poll_error = false;
                        let active = st.is_active();
                        if st != self.status {
                            let was_connecting = matches!(
                                self.status.state.as_str(),
                                "connecting" | "reconnecting"
                            );
                            if !st.is_connected() {
                                self.show_peers = false;
                            } else if was_connecting {
                                let name = st
                                    .gateway_name
                                    .as_deref()
                                    .or(st.gateway_id.as_deref())
                                    .unwrap_or("LAN")
                                    .to_string();
                                out.toast = Some(LanToast::Connected(name));
                            }
                            self.status = st;
                            out.changed = true;
                        }
                        if !self.busy && active != self.lan_lease_held {
                            self.sync_lan_lease_async(active);
                        }
                    }
                }
                Ok(OpResult::Status { epoch, res: Err(_) }) => {
                    // Retain last known status and keep polling on a finite backoff instead of
                    // dropping into idle / infinite polling interval on a transient IPC failure.
                    if epoch == self.status_epoch {
                        self.status_poll_error = true;
                    }
                    self.status_rx = None;
                }
                Err(TryRecvError::Empty) => {}
                _ => {
                    self.status_rx = None;
                }
            }
        }

        if let Some(rx) = &self.op_rx {
            match rx.try_recv() {
                Ok(OpResult::Connected { epoch, name, res, wifi_ps }) => {
                    self.op_rx = None;
                    if epoch != self.generation {
                        if res.is_ok() {
                            let prefix = self.prefix.clone();
                            let run_dir = self.wifi_ps_run_dir.clone();
                            let backend = self.wifi_ps_backend.clone();
                            let my_gen = self.bump_wifi_ps_gen();
                            let (tx, rx) = mpsc::channel();
                            self.wifi_ps_rx = Some(rx);
                            std::thread::spawn(move || {
                                let ps = lan::reset_account_at_with_backend(
                                    &prefix,
                                    &lan::socket_path(),
                                    &run_dir,
                                    backend.as_ref(),
                                );
                                let _ = tx.send((my_gen, ps));
                            });
                        }
                    } else {
                        self.status_epoch = self.status_epoch.wrapping_add(1);
                        self.busy = false;
                        self.busy_gateway = None;
                        out.changed = true;
                        match res {
                            Ok(st) => {
                                let connected_now = st.is_connected();
                                self.lan_lease_held = st.is_active();
                                self.status = st;
                                self.error = None;
                                if connected_now {
                                    out.toast = Some(LanToast::Connected(name));
                                }
                            }
                            Err(e) => {
                                self.lan_lease_held = false;
                                self.error = Some(e.clone());
                                out.toast = Some(LanToast::Failed(e));
                            }
                        }
                        if let Some(ps) = wifi_ps {
                            out.wifi_ps_state = Some(ps);
                        }
                    }
                }
                Ok(OpResult::Disconnected { epoch, status, wifi_ps }) => {
                    self.op_rx = None;
                    if epoch == self.generation {
                        self.status_epoch = self.status_epoch.wrapping_add(1);
                        self.busy = false;
                        self.busy_gateway = None;
                        self.status = status;
                        self.status_poll_error = false;
                        self.show_peers = false;
                        self.lan_lease_held = wifi_ps.lan_active();
                        out.wifi_ps_state = Some(wifi_ps);
                        out.changed = true;
                        out.toast = Some(LanToast::Disconnected);
                    }
                }
                Ok(OpResult::CodeApplied { epoch, res }) => {
                    self.op_rx = None;
                    if epoch == self.generation {
                        self.busy = false;
                        out.changed = true;
                        match res {
                            Ok(()) => {
                                self.error = None;
                                out.toast = Some(LanToast::CodeApplied);
                                self.refresh_gateways();
                            }
                            Err(e) => {
                                self.error = Some(e.clone());
                                out.toast = Some(LanToast::Failed(e));
                            }
                        }
                    }
                }
                Ok(OpResult::InviteAccepted { epoch, name, res }) => {
                    self.op_rx = None;
                    if epoch == self.generation {
                        self.busy = false;
                        self.busy_gateway = None;
                        out.changed = true;
                        match res {
                            Ok(()) => {
                                self.error = None;
                                out.toast = Some(LanToast::InviteAccepted(name));
                                self.refresh_gateways();
                            }
                            Err(e) => {
                                self.error = Some(e.clone());
                                out.toast = Some(LanToast::Failed(e));
                            }
                        }
                    }
                }
                Err(TryRecvError::Empty) => {}
                _ => {
                    self.busy = false;
                    self.busy_gateway = None;
                    self.op_rx = None;
                }
            }
        }

        if page_open && signed_in && self.gateways.is_none() && !self.loading_gateways && !self.gateways_fetched {
            self.refresh_gateways();
            out.changed = true;
        }

        if self.startup_poll_pending && self.status_rx.is_none() {
            self.startup_poll_pending = false;
            self.poll_status_async(now);
            return out;
        }

        let interval = if page_open {
            STATUS_POLL_ACTIVE
        } else if self.status.is_active() || self.status_poll_error {
            STATUS_POLL_BG
        } else {
            f64::INFINITY
        };
        if now - self.last_status_poll >= interval {
            self.poll_status_async(now);
        }

        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    #[derive(Default)]
    struct MockBackend {
        calls: Mutex<Vec<bool>>,
    }
    impl Backend for MockBackend {
        fn apply(&self, enabled: bool) -> wifi_power_save::ApplyOutcome {
            self.calls.lock().unwrap().push(enabled);
            wifi_power_save::ApplyOutcome::Applied
        }
    }

    fn wait_poll(lan: &mut LanUi, now: f64) -> LanPoll {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let p = lan.poll(now, false, true);
            if p.wifi_ps_state.is_some() || lan.wifi_ps_rx.is_none() && lan.status_rx.is_none() {
                return p;
            }
            if Instant::now() >= deadline {
                return p;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn releases_stale_lan_lease_on_initial_idle_poll_and_acquires_when_active() {
        let dir = std::env::temp_dir().join(format!("gizlet-lan-ui-wifi-ps-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let prefix = dir.join("prefix");
        let run_dir = dir.join("run");
        std::fs::create_dir_all(&prefix).unwrap();
        std::fs::create_dir_all(&run_dir).unwrap();
        let backend = Arc::new(MockBackend::default());

        // Seed a stale LAN lease before constructing LanUi with no daemon socket.
        wifi_power_save::acquire_at(&prefix, &run_dir, LeaseReason::Lan, None, backend.as_ref());
        let mut lan = LanUi::new(prefix.clone());
        lan.binary_available = true;
        lan.set_wifi_ps_for_test(run_dir.clone(), backend.clone());
        assert!(lan.lan_lease_held);

        let _ = lan.poll(0.0, false, true);
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut released = None;
        while Instant::now() < deadline {
            let p = lan.poll(0.1, false, true);
            if let Some(st) = p.wifi_ps_state {
                released = Some(st);
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let released = released.expect("stale LAN lease must be released after idle status poll");
        assert!(!released.lan_active());
        assert!(released.effective);

        // When status transitions to active, LanUi acquires the LAN lease asynchronously.
        let (tx, rx) = mpsc::channel();
        lan.status_rx = Some(rx);
        tx.send(OpResult::Status {
            epoch: lan.status_epoch,
            res: Ok(DaemonStatus {
                mode: "client".into(),
                state: "connected".into(),
                ..DaemonStatus::default()
            }),
        })
        .unwrap();
        let _ = lan.poll(1.0, false, true);
        let p = wait_poll(&mut lan, 1.1);
        let acquired = p.wifi_ps_state.expect("connected status must acquire LAN lease");
        assert!(acquired.lan_active());
        assert!(!acquired.effective);

        // Stale idle status reply sampled before a newer connect/disconnect epoch is discarded.
        let stale_epoch = lan.status_epoch;
        lan.status_epoch = lan.status_epoch.wrapping_add(1);
        let (tx, rx) = mpsc::channel();
        lan.status_rx = Some(rx);
        tx.send(OpResult::Status {
            epoch: stale_epoch,
            res: Ok(DaemonStatus::idle()),
        })
        .unwrap();
        let p = lan.poll(2.0, false, true);
        assert!(!p.changed);
        assert!(lan.status.is_connected(), "stale idle status must not overwrite active session");
        assert!(lan.lan_lease_held);
        assert!(wifi_power_save::is_reason_active_at(&prefix, &run_dir, LeaseReason::Lan));

        // Guarded connect failure cleanup for a superseded generation keeps the newer LAN lease.
        let old_gen = 1u64;
        let current_gen = Arc::new(AtomicU64::new(2));
        let skipped = wifi_power_save::release_if_at(
            &prefix,
            &run_dir,
            LeaseReason::Lan,
            || current_gen.load(Ordering::Acquire) == old_gen,
            backend.as_ref(),
        );
        assert_eq!(skipped, None);
        assert!(wifi_power_save::is_reason_active_at(&prefix, &run_dir, LeaseReason::Lan));

        // An idle status poll started while connect() was in flight must be discarded
        // even if it arrives after Connected has cleared `busy` and installed the lease.
        lan.busy = true;
        let in_flight_epoch = lan.status_epoch;
        let (st_tx, st_rx) = mpsc::channel();
        lan.status_rx = Some(st_rx);
        let (op_tx, op_rx) = mpsc::channel();
        lan.op_rx = Some(op_rx);
        let active_ps = wifi_power_save::acquire_at(
            &prefix,
            &run_dir,
            LeaseReason::Lan,
            None,
            backend.as_ref(),
        );
        op_tx
            .send(OpResult::Connected {
                epoch: lan.generation,
                name: "Desk".into(),
                res: Ok(DaemonStatus {
                    mode: "client".into(),
                    state: "connected".into(),
                    ..DaemonStatus::default()
                }),
                wifi_ps: Some(active_ps),
            })
            .unwrap();
        let p = lan.poll(3.0, false, true);
        assert!(p.changed);
        assert!(!lan.busy);
        st_tx
            .send(OpResult::Status {
                epoch: in_flight_epoch,
                res: Ok(DaemonStatus::idle()),
            })
            .unwrap();
        let p2 = lan.poll(3.1, false, true);
        assert!(!p2.changed);
        assert!(lan.status.is_connected());
        assert!(lan.lan_lease_held);
        assert!(wifi_power_save::is_reason_active_at(&prefix, &run_dir, LeaseReason::Lan));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn connected_toast_waits_for_connected_state_instead_of_connecting() {
        let dir = std::env::temp_dir().join(format!("gizlet-lan-ui-toast-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let prefix = dir.join("prefix");
        let run_dir = dir.join("run");
        std::fs::create_dir_all(&prefix).unwrap();
        std::fs::create_dir_all(&run_dir).unwrap();
        let backend = Arc::new(MockBackend::default());

        let mut lan = LanUi::new(prefix.clone());
        lan.binary_available = true;
        lan.set_wifi_ps_for_test(run_dir, backend);

        // Initial IPC connect returns state="connecting" -> must NOT emit Connected toast yet.
        let (op_tx, op_rx) = mpsc::channel();
        lan.op_rx = Some(op_rx);
        op_tx
            .send(OpResult::Connected {
                epoch: lan.generation,
                name: "Weekend".into(),
                res: Ok(DaemonStatus {
                    mode: "client".into(),
                    state: "connecting".into(),
                    gateway_id: Some("gw_1".into()),
                    ..DaemonStatus::default()
                }),
                wifi_ps: None,
            })
            .unwrap();
        let p = lan.poll(1.0, true, true);
        assert!(p.changed);
        assert_eq!(p.toast, None);

        // Once status transitions from connecting -> connected, emit Connected toast.
        let (st_tx, st_rx) = mpsc::channel();
        lan.status_rx = Some(st_rx);
        st_tx
            .send(OpResult::Status {
                epoch: lan.status_epoch,
                res: Ok(DaemonStatus {
                    mode: "client".into(),
                    state: "connected".into(),
                    gateway_id: Some("gw_1".into()),
                    gateway_name: Some("Weekend".into()),
                    ipv4: Some("10.199.1.4/24".into()),
                    ..DaemonStatus::default()
                }),
            })
            .unwrap();
        let p2 = lan.poll(1.5, true, true);
        assert!(p2.changed);
        assert_eq!(p2.toast, Some(LanToast::Connected("Weekend".into())));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
