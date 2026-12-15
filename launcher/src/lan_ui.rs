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
    Gateways(Result<Vec<LanGateway>, String>),
    Status(DaemonStatus),
    Connected { name: String, res: Result<DaemonStatus, String> },
    Disconnected(DaemonStatus),
    CodeApplied(Result<(), String>),
    InviteAccepted { name: String, res: Result<(), String> },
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
        self.gateways = None;
        self.loading_gateways = false;
        self.error = None;
        self.show_peers = false;
        self.auto_attempted = false;
        if self.status.is_active() {
            self.disconnect();
        }
    }

    /// Triggers a refresh of `GET /api/v1/me/gateways` off the UI thread.
    pub fn refresh_gateways(&mut self) {
        if self.loading_gateways {
            return;
        }
        self.loading_gateways = true;
        self.error = None;
        let prefix = self.prefix.clone();
        let (tx, rx) = mpsc::channel();
        self.list_rx = Some(rx);
        std::thread::spawn(move || {
            let store = Store::new(&Library::new(prefix));
            let res = store.list_gateways().map_err(|e| e.to_string());
            let _ = tx.send(OpResult::Gateways(res));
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
        let prefix = self.prefix.clone();
        let (tx, rx) = mpsc::channel();
        self.op_rx = Some(rx);
        std::thread::spawn(move || {
            let store = Store::new(&Library::new(prefix.clone()));
            let Some(token) = store.session_token() else {
                let _ = tx.send(OpResult::Connected {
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
            if res.is_ok() {
                let _ = SavedLanGateway {
                    gateway_id,
                    gateway_name: gateway_name.clone(),
                    auto_connect: true,
                }
                .save(&prefix);
            }
            let _ = tx.send(OpResult::Connected { name: gateway_name, res });
        });
    }

    /// Disconnects from the active Gateway and clears auto-reconnect.
    pub fn disconnect(&mut self) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.show_peers = false;
        self.error = None;
        let prefix = self.prefix.clone();
        let (tx, rx) = mpsc::channel();
        self.op_rx = Some(rx);
        std::thread::spawn(move || {
            SavedLanGateway::clear(&prefix);
            let st = lan::disconnect();
            let _ = tx.send(OpResult::Disconnected(st));
        });
    }

    /// Submits an 8-character join code to apply to a friend's Gateway.
    pub fn apply_join_code(&mut self, code: String) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        let prefix = self.prefix.clone();
        let (tx, rx) = mpsc::channel();
        self.op_rx = Some(rx);
        std::thread::spawn(move || {
            let store = Store::new(&Library::new(prefix));
            let res = store.apply_gateway_code(&code).map_err(|e| e.to_string());
            let _ = tx.send(OpResult::CodeApplied(res));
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
        let prefix = self.prefix.clone();
        let (tx, rx) = mpsc::channel();
        self.op_rx = Some(rx);
        std::thread::spawn(move || {
            let store = Store::new(&Library::new(prefix));
            let res = store
                .approve_gateway_member(&gateway_id, &user_id)
                .map_err(|e| e.to_string());
            let _ = tx.send(OpResult::InviteAccepted {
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

        if let Some(rx) = &self.list_rx {
            match rx.try_recv() {
                Ok(OpResult::Gateways(Ok(list))) => {
                    self.gateways = Some(list);
                    self.loading_gateways = false;
                    self.error = None;
                    self.list_rx = None;
                    out.changed = true;
                }
                Ok(OpResult::Gateways(Err(e))) => {
                    self.loading_gateways = false;
                    self.error = Some(e);
                    self.list_rx = None;
                    out.changed = true;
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
                Ok(OpResult::Status(st)) => {
                    if st != self.status {
                        if !st.is_connected() {
                            self.show_peers = false;
                        }
                        self.status = st;
                        out.changed = true;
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
                Ok(OpResult::Connected { name, res }) => {
                    self.busy = false;
                    self.busy_gateway = None;
                    self.op_rx = None;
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
                Ok(OpResult::Disconnected(st)) => {
                    self.busy = false;
                    self.busy_gateway = None;
                    self.op_rx = None;
                    self.status = st;
                    self.show_peers = false;
                    out.changed = true;
                    out.toast = Some(LanToast::Disconnected);
                }
                Ok(OpResult::CodeApplied(res)) => {
                    self.busy = false;
                    self.op_rx = None;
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
                Ok(OpResult::InviteAccepted { name, res }) => {
                    self.busy = false;
                    self.busy_gateway = None;
                    self.op_rx = None;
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
                Err(TryRecvError::Empty) => {}
                _ => {
                    self.busy = false;
                    self.busy_gateway = None;
                    self.op_rx = None;
                }
            }
        }

        if page_open && signed_in && self.gateways.is_none() && !self.loading_gateways {
            self.refresh_gateways();
            out.changed = true;
        }

        let interval = if page_open {
            STATUS_POLL_ACTIVE
        } else if self.status.is_active() {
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
