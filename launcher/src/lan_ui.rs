//! Settings → Virtual LAN (`Category::Nets`) state manager and background worker.
//!
//! All control-plane HTTP requests (`GET /api/v1/me/gateways`, `/apply`, `/approve`)
//! and `gizlet-lan` Unix-socket IPC calls run off the UI thread so the Launcher
//! stays responsive at 60 fps.

use gizlet_launcher::apps::Library;
use gizlet_launcher::lan::{self, DaemonStatus, SavedLanGateway};
use gizlet_launcher::remote::lan::Identity;
use gizlet_launcher::sites;
use gizlet_launcher::store::{LanGateway, Store};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};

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
}

enum OpResult {
    Gateways { epoch: u64, res: Result<Vec<LanGateway>, String> },
    Status(Result<DaemonStatus, String>),
    Connected { epoch: u64, name: String, res: Result<DaemonStatus, String> },
    Disconnected { epoch: u64, status: DaemonStatus },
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
    last_status_poll: f64,
    auto_attempted: bool,
    gateways_fetched: bool,
    status_poll_error: bool,
    was_signed_in: bool,
    generation: u64,
    prefix: PathBuf,
}

impl LanUi {
    pub fn new(prefix: PathBuf) -> Self {
        Self {
            status: DaemonStatus::idle(),
            gateways: None,
            loading_gateways: false,
            busy: false,
            busy_gateway: None,
            show_peers: false,
            binary_available: lan::is_available(),
            error: None,
            list_rx: None,
            status_rx: None,
            op_rx: None,
            last_status_poll: -100.0,
            auto_attempted: false,
            gateways_fetched: false,
            status_poll_error: false,
            was_signed_in: false,
            generation: 0,
            prefix,
        }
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
        let prefix = self.prefix.clone();
        std::thread::spawn(move || {
            lan::reset_account(&prefix);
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
            let store = Store::new(&Library::new(prefix));
            let res = store.list_gateways().map_err(|e| e.to_string());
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
        let prefix = self.prefix.clone();
        let (tx, rx) = mpsc::channel();
        self.op_rx = Some(rx);
        std::thread::spawn(move || {
            let store = Store::new(&Library::new(prefix.clone()));
            let Some(token) = store.session_token() else {
                let _ = tx.send(OpResult::Connected {
                    epoch,
                    name: gateway_name,
                    res: Err("not signed in".into()),
                });
                return;
            };
            let api_base = sites::current(&prefix).origin();
            let lan_key = Identity::load(&prefix).map(|id| id.key());
            let res = lan::connect(
                &gateway_id,
                &api_base,
                &token,
                hostname.as_deref(),
                lan_key.as_deref(),
            );
            // Re-verify the account session did not change or sign out while connecting so a raced
            // worker can never leave credentials or an auto-connect target behind after logout.
            if res.is_ok() {
                if store.session_token().as_deref() == Some(token.as_str()) {
                    let _ = SavedLanGateway {
                        gateway_id,
                        gateway_name: gateway_name.clone(),
                        auto_connect: true,
                    }
                    .save(&prefix);
                } else {
                    lan::reset_account(&prefix);
                    let _ = tx.send(OpResult::Connected {
                        epoch,
                        name: gateway_name,
                        res: Err("signed out".into()),
                    });
                    return;
                }
            }
            let _ = tx.send(OpResult::Connected { epoch, name: gateway_name, res });
        });
    }

    /// Disconnects from the active Gateway and clears auto-reconnect.
    ///
    /// Always proceeds even if another operation (such as a slow connect) is in flight by bumping
    /// `generation`, discarding stale replies, and tearing down the daemon unconditionally.
    pub fn disconnect(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.busy = true;
        self.busy_gateway = None;
        self.show_peers = false;
        self.error = None;
        let epoch = self.generation;
        let prefix = self.prefix.clone();
        let (tx, rx) = mpsc::channel();
        self.op_rx = Some(rx);
        std::thread::spawn(move || {
            SavedLanGateway::clear(&prefix);
            let status = lan::disconnect();
            let _ = tx.send(OpResult::Disconnected { epoch, status });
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
            let store = Store::new(&Library::new(prefix));
            let res = store.apply_gateway_code(&code).map_err(|e| e.to_string());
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
            let store = Store::new(&Library::new(prefix));
            let res = store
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
        let (tx, rx) = mpsc::channel();
        self.status_rx = Some(rx);
        std::thread::spawn(move || {
            let _ = tx.send(OpResult::Status(lan::query_status()));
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

        if let Some(rx) = &self.status_rx {
            match rx.try_recv() {
                Ok(OpResult::Status(Ok(st))) => {
                    self.status_poll_error = false;
                    if st != self.status {
                        if !st.is_connected() {
                            self.show_peers = false;
                        }
                        self.status = st;
                        out.changed = true;
                    }
                    self.status_rx = None;
                }
                Ok(OpResult::Status(Err(_))) => {
                    // Retain last known status and keep polling on a finite backoff instead of
                    // dropping into idle / infinite polling interval on a transient IPC failure.
                    self.status_poll_error = true;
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
                Ok(OpResult::Connected { epoch, name, res }) => {
                    self.op_rx = None;
                    if epoch != self.generation {
                        if res.is_ok() {
                            let prefix = self.prefix.clone();
                            std::thread::spawn(move || lan::reset_account(&prefix));
                        }
                    } else {
                        self.busy = false;
                        self.busy_gateway = None;
                        out.changed = true;
                        match res {
                            Ok(st) => {
                                self.status = st;
                                self.error = None;
                                out.toast = Some(LanToast::Connected(name));
                            }
                            Err(e) => {
                                self.error = Some(e.clone());
                                out.toast = Some(LanToast::Failed(e));
                            }
                        }
                    }
                }
                Ok(OpResult::Disconnected { epoch, status }) => {
                    self.op_rx = None;
                    if epoch == self.generation {
                        self.busy = false;
                        self.busy_gateway = None;
                        self.status = status;
                        self.status_poll_error = false;
                        self.show_peers = false;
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
