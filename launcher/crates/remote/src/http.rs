//! The service's HTTP server: hyper on one tokio thread, with file work,
//! installs and commands on blocking threads.
//!
//! It serves computers over HTTPS with the LAN key, and browsers over HTTP
//! once Browser Access is on, and only the account the handheld is signed
//! in to ([`super::lan`]):
//! without a session every `/api/` request is refused (401), and `/` is the
//! page that signs a browser in through gizlet.io. Web pages elsewhere
//! cannot use a session either:
//! - `Host` must name the handheld as no other site can: an IP address,
//!   `localhost`, or its own name, alone or with `.local` (421 otherwise), so
//!   a site that points its own name at the handheld (DNS rebinding) is refused.
//! - A request that changes something and names another page as its
//!   `Origin` is refused; `curl` and other tools send no `Origin` and are served.
//! - A browser's session is an `HttpOnly`, `SameSite=Strict` cookie.

use super::lan::{self, ClientKind, Nonces, Refused, Sessions, TrustedKeys};
use super::upload::{Uploads, WriteError, ABANDONED, CHUNK};
use super::{logs, programs, system, Notice, NoticeEvent, Status};
use bytes::Bytes;
use gizlet_account::wifi_access::{Identity, LanSnapshot, RemoteSettings};
use gizlet_account::Device;
use gizlet_base::network::BootInstant;
use gizlet_device::awake::Awake;
use gizlet_packages::apps::Library;
use gizlet_packages::files::{self, FsError, Root};
use gizlet_packages::store::FileOrigin;
use gizlet_packages::zip::ZipWriter;
use http_body_util::{combinators::UnsyncBoxBody, BodyExt, Full, Limited, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::header::{self, HeaderMap, HeaderValue};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use serde::Deserialize;
use serde_json::json;
use std::convert::Infallible;
use std::io::{BufRead, Write};
use std::net::IpAddr;
use std::os::fd::AsRawFd;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;

type Error = Box<dyn std::error::Error + Send + Sync>;
type Body = UnsyncBoxBody<Bytes, Error>;

const INDEX: &str = include_str!("web/index.html");
const SCRIPT: &str = include_str!("web/app.js");
const STYLE: &str = include_str!("web/style.css");
const GATE: &str = include_str!("web/gate.html");
const CALLBACK: &str = include_str!("web/callback.html");
const LAN_SCRIPT: &str = include_str!("web/lan.js");

const MAX_CONNECTIONS: usize = 64;
/// How long a chunk's body may pause before the request is dropped.
const BODY_IDLE: Duration = Duration::from_secs(30);
/// How long a JSON request's body may take, so requests that never send one
/// cannot hold the connections.
const JSON_BODY: Duration = Duration::from_secs(10);
const READ_BLOCK: usize = 256 * 1024;
/// How often a followed log says it is still there when nothing is logged.
const LOG_KEEPALIVE: Duration = Duration::from_secs(15);
/// How long a TLS handshake may take.
const HANDSHAKE: Duration = Duration::from_secs(30);
/// How often the handheld asks gizlet.io whether it is still signed in.
const ACCOUNT_CHECK: Duration = Duration::from_secs(600);
/// How soon it asks again while it does not know its account's id yet, as
/// after a boot before Wi-Fi connected on a device signed in before tickets.
const ACCOUNT_RETRY: Duration = Duration::from_secs(30);
/// How soon to retry reporting this device's LAN addresses to gizlet.io after
/// a failed attempt (for example transient DNS timeouts right after Wi-Fi connects).
const REPORT_RETRY: Duration = Duration::from_secs(15);

#[derive(Default)]
struct ReportState {
    /// The LAN hostname and addresses gizlet.io last confirmed receiving.
    reported: Option<LanSnapshot>,
    /// When the last report attempt finished and the snapshot it attempted.
    last_attempt: Option<(BootInstant, LanSnapshot)>,
}

impl ReportState {
    fn should_report(&self, now: BootInstant, current: &LanSnapshot) -> bool {
        if self.reported.as_ref() == Some(current) {
            return false;
        }
        let Some((attempted_at, attempted)) = &self.last_attempt else {
            return true;
        };
        if attempted != current {
            return true;
        }
        if current.addresses.is_empty() {
            return false;
        }
        now.saturating_duration_since(*attempted_at) >= REPORT_RETRY
    }

    fn finish(&mut self, finished_at: BootInstant, attempted: LanSnapshot, reported: Option<LanSnapshot>) {
        if let Some(snapshot) = reported {
            self.reported = Some(snapshot.clone());
            self.last_attempt = Some((finished_at, snapshot));
        } else {
            self.last_attempt = Some((finished_at, attempted));
        }
    }
}

/// Why the service stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    /// SIGTERM, as systemd stops it.
    Stopped,
    /// The handheld signed out, here.
    SignedOut,
    /// gizlet.io no longer knows the handheld's session.
    SignedOutOnSite,
    SwitchedOff,
    /// A new LAN key: the service starts again with it.
    KeyChanged,
}

/// Serves until SIGTERM, a sign-out or the switch going off, then deletes
/// unfinished uploads. Signed out, it serves nothing and returns at once.
pub fn serve(prefix: PathBuf) -> Result<(), String> {
    let Some(lan) = Lan::open(&prefix)? else {
        eprintln!("gizlet remote: this device is not signed in to a Gizlet account, so Wi-Fi Access serves nothing");
        return Ok(());
    };
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| format!("cannot start: {e}"))?;
    let (server, end) = runtime.block_on(async move {
        let (listener, port) = bind("GIZLET_REMOTE_PORT", if cfg!(feature = "gizlet-os") { &[80, 8080, 0] } else { &[8080, 8081, 0] }).await?;
        let (tls, tls_port) = bind("GIZLET_REMOTE_TLS_PORT", if cfg!(feature = "gizlet-os") { &[443, 8443, 0] } else { &[8443, 8444, 0] }).await?;
        let server = Arc::new(Server::new(prefix, port, Some(tls_port), lan));
        // What a service before this one left on its way to being installed.
        let _ = std::fs::remove_dir_all(super::uploads_dir(&server.prefix));
        eprintln!("gizlet remote: serving on port {port} and https {tls_port}, for {}", server.lan.account.lock().unwrap().label);
        server.publish_dnssd();
        if let Err(error) = server.write_status() {
            server.withdraw();
            return Err(error);
        }
        server.announce_online();
        let end = run(server.clone(), listener, tls, stopped()).await;
        server.uploads.cancel_all();
        Ok::<_, String>((server, end))
    })?;
    // Dropping the runtime waits for the installs and updates still running.
    // Only then is the status gone, so no other page starts (and empties
    // remote-uploads) while this one still uses it.
    drop(runtime);
    server.withdraw();
    server.remove_status();
    match end {
        End::KeyChanged => Err("the LAN key changed: starting again with the new one".into()),
        End::SignedOutOnSite => {
            eprintln!("gizlet remote: gizlet.io signed this device out, so Wi-Fi Access stopped");
            server.notice(NoticeEvent::SignedOut, "");
            Ok(())
        }
        End::SignedOut => {
            eprintln!("gizlet remote: this device signed out, so Wi-Fi Access stopped");
            Ok(())
        }
        End::SwitchedOff | End::Stopped => Ok(()),
    }
}

fn enable_tcp_keepalive(stream: &tokio::net::TcpStream) {
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        let fd = stream.as_raw_fd();
        let on: libc::c_int = 1;
        unsafe {
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_KEEPALIVE,
                (&on as *const libc::c_int).cast(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            );
            #[cfg(target_os = "linux")]
            {
                let idle: libc::c_int = 30;
                let intvl: libc::c_int = 10;
                let cnt: libc::c_int = 3;
                libc::setsockopt(
                    fd,
                    libc::IPPROTO_TCP,
                    libc::TCP_KEEPIDLE,
                    (&idle as *const libc::c_int).cast(),
                    std::mem::size_of::<libc::c_int>() as libc::socklen_t,
                );
                libc::setsockopt(
                    fd,
                    libc::IPPROTO_TCP,
                    libc::TCP_KEEPINTVL,
                    (&intvl as *const libc::c_int).cast(),
                    std::mem::size_of::<libc::c_int>() as libc::socklen_t,
                );
                libc::setsockopt(
                    fd,
                    libc::IPPROTO_TCP,
                    libc::TCP_KEEPCNT,
                    (&cnt as *const libc::c_int).cast(),
                    std::mem::size_of::<libc::c_int>() as libc::socklen_t,
                );
            }
        }
    }
    #[cfg(not(unix))]
    let _ = stream;
}

/// Accepts connections on both ports until `stop`, or until the handheld
/// signs out or the switch goes off.
async fn run(server: Arc<Server>, http: TcpListener, tls: TcpListener, stop: impl std::future::Future<Output = ()>) -> End {
    let acceptor = match server.lan.tls_config() {
        Ok(config) => tokio_rustls::TlsAcceptor::from(Arc::new(config)),
        Err(error) => {
            eprintln!("gizlet remote: cannot use the LAN key for HTTPS: {error}");
            return End::KeyChanged;
        }
    };
    let connections = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let mut tick = tokio::time::interval(Duration::from_secs(2));
    tokio::pin!(stop);
    loop {
        tokio::select! {
            accepted = http.accept() => {
                let Ok((stream, peer)) = accepted else {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                };
                enable_tcp_keepalive(&stream);
                let Ok(permit) = connections.clone().try_acquire_owned() else { continue };
                let conn = Conn { tls: false, peer: peer.ip().to_canonical() };
                tokio::spawn(connection(server.clone(), TokioIo::new(stream), conn, permit));
            }
            accepted = tls.accept() => {
                let Ok((stream, peer)) = accepted else {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                };
                enable_tcp_keepalive(&stream);
                let Ok(permit) = connections.clone().try_acquire_owned() else { continue };
                let conn = Conn { tls: true, peer: peer.ip().to_canonical() };
                let (server, acceptor) = (server.clone(), acceptor.clone());
                tokio::spawn(async move {
                    match tokio::time::timeout(HANDSHAKE, acceptor.accept(stream)).await {
                        Ok(Ok(stream)) => connection(server, TokioIo::new(stream), conn, permit).await,
                        Ok(Err(error)) => eprintln!("gizlet remote: HTTPS handshake from {} failed: {error}", conn.peer),
                        Err(_) => eprintln!("gizlet remote: HTTPS handshake from {} timed out after {}s", conn.peer, HANDSHAKE.as_secs()),
                    }
                });
            }
            _ = tick.tick() => {
                server.awake.tick();
                for id in server.uploads.expire(ABANDONED) {
                    eprintln!("gizlet remote: cancelled the upload {id}, which nothing came for");
                }
                if let Some(end) = server.lan_tick() {
                    break end;
                }
            }
            () = &mut stop => break End::Stopped,
        }
    }
}

async fn connection<I>(server: Arc<Server>, io: TokioIo<I>, conn: Conn, permit: tokio::sync::OwnedSemaphorePermit)
where
    I: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let service = service_fn(move |request| {
        let server = server.clone();
        async move { Ok::<_, Infallible>(server.handle(request, conn).await) }
    });
    let _ = http1::Builder::new().timer(TokioTimer::new()).header_read_timeout(Duration::from_secs(30)).serve_connection(io, service).await;
    drop(permit);
}

/// One of `defaults` where it can, the first free; `env` chooses one (0 for
/// any free port), and `GIZLET_REMOTE_HOST` one address to listen on, such
/// as `127.0.0.1` for tests and previews that should not reach the network.
async fn bind(env: &str, defaults: &[u16]) -> Result<(TcpListener, u16), String> {
    let chosen: Option<u16> = std::env::var(env).ok().and_then(|p| p.parse().ok());
    let ports = chosen.as_ref().map(std::slice::from_ref).unwrap_or(defaults);
    // Both families on one socket where the system has IPv6 (Linux and macOS
    // accept IPv4 on it as mapped addresses), IPv4 alone where it has not.
    let hosts = std::env::var("GIZLET_REMOTE_HOST").map(|host| vec![host]).unwrap_or_else(|_| vec!["::".into(), "0.0.0.0".into()]);
    let mut last = None;
    for &port in ports {
        for any in &hosts {
            match TcpListener::bind((any.as_str(), port)).await {
                Ok(listener) => {
                    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
                    return Ok((listener, port));
                }
                Err(error) => last = Some(error),
            }
        }
    }
    Err(format!("cannot listen: {}", last.map(|e| e.to_string()).unwrap_or_default()))
}

async fn stopped() {
    if let Ok(mut term) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
        term.recv().await;
        return;
    }
    std::future::pending::<()>().await
}

/// How a request came: over HTTPS (a computer) or HTTP (a browser), from where.
#[derive(Clone, Copy, Debug)]
struct Conn {
    tls: bool,
    peer: IpAddr,
}

impl Conn {
    fn kind(&self) -> ClientKind {
        if self.tls { ClientKind::Desktop } else { ClientKind::Browser }
    }

    fn scheme(&self) -> &'static str {
        if self.tls { "https" } else { "http" }
    }
}

/// Who the handheld is signed in as, as the service last read it.
struct AccountView {
    user_id: String,
    label: String,
}

/// Wi-Fi Access: the LAN key, the keys tickets are signed with, and the
/// nonces and sessions given out.
struct Lan {
    identity: Identity,
    /// The key file as the service started with it: it stops once that changes.
    saved: Vec<u8>,
    keys: Mutex<TrustedKeys>,
    nonces: Mutex<Nonces>,
    sessions: Mutex<Sessions>,
    account: Mutex<AccountView>,
    /// The official site, where browsers confirm.
    site: String,
    /// Whether to tell gizlet.io and ask it: off in tests.
    online: bool,
    checking: AtomicBool,
    checked: Mutex<BootInstant>,
    /// The account check found the session gone.
    signed_out_on_site: AtomicBool,
    /// Whether a `PUT /api/v1/me/device` report is already in flight.
    reporting: AtomicBool,
    /// The addresses last confirmed by gizlet.io and retry pacing on failure.
    report: Mutex<ReportState>,
    /// Browser Access, as the switch last said.
    browsers: AtomicBool,
}

impl Lan {
    /// Wi-Fi Access for the account the handheld is signed in to; None while
    /// signed out. Signed in by a Launcher that did not keep the account's
    /// id, the first tick asks gizlet.io for it.
    fn open(prefix: &Path) -> Result<Option<Lan>, String> {
        let Some(account) = Device::new(prefix).account() else { return Ok(None) };
        let identity = Identity::ensure(prefix, gizlet_base::machine::hostname().trim())?;
        let saved = std::fs::read(Identity::path(prefix)).map_err(|e| format!("{}: {e}", Identity::path(prefix).display()))?;
        let lan = Lan::new(identity, saved, TrustedKeys::load(prefix), &account.user_id, account.label(), gizlet_base::sites::current(prefix).origin(), true);
        lan.browsers.store(RemoteSettings::load(prefix).browsers, Ordering::Release);
        Ok(Some(lan))
    }

    fn new(identity: Identity, saved: Vec<u8>, keys: TrustedKeys, user_id: &str, label: &str, site: String, online: bool) -> Lan {
        Lan {
            identity,
            saved,
            keys: Mutex::new(keys),
            nonces: Mutex::new(Nonces::default()),
            sessions: Mutex::new(Sessions::default()),
            account: Mutex::new(AccountView { user_id: user_id.to_string(), label: label.to_string() }),
            site,
            online,
            checking: AtomicBool::new(false),
            // Without the account's id, the first tick asks.
            checked: Mutex::new(if user_id.is_empty() { BootInstant::now().checked_sub(ACCOUNT_CHECK).unwrap_or_else(|| BootInstant::from_millis(0)) } else { BootInstant::now() }),
            signed_out_on_site: AtomicBool::new(false),
            reporting: AtomicBool::new(false),
            report: Mutex::new(ReportState::default()),
            browsers: AtomicBool::new(false),
        }
    }

    /// TLS through ring, as every client's (`gizlet_base::http::install_tls`).
    #[allow(deprecated)]
    fn tls_config(&self) -> Result<rustls::ServerConfig, String> {
        use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| e.to_string())?
            .with_no_client_auth()
            .with_single_cert(vec![CertificateDer::from(self.identity.cert().to_vec())], PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.identity.pkcs8().to_vec())))
            .map_err(|e| e.to_string())?;
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(config)
    }
}

pub struct Server {
    prefix: PathBuf,
    root: Root,
    port: u16,
    tls_port: Option<u16>,
    uploads: Uploads,
    awake: Arc<Awake>,
    /// Held by installs, removals and updates, which run one at a time.
    jobs: Mutex<()>,
    lan: Lan,
}

impl Server {
    fn new(prefix: PathBuf, port: u16, tls_port: Option<u16>, lan: Lan) -> Server {
        let data = if cfg!(feature = "gizlet-os") {
            PathBuf::from(gizlet_base::paths::system_data_root())
        } else {
            prefix.clone()
        };
        Server {
            root: Root::new(PathBuf::from("/")).reserving(&data),
            prefix,
            port,
            tls_port,
            uploads: Uploads::default(),
            awake: Arc::new(Awake::default()),
            jobs: Mutex::new(()),
            lan,
        }
    }

    /// Has systemd-resolved announce the service before status advertises
    /// readiness, so `reload_resolved()` finishes before the accept loop starts.
    fn publish_dnssd(&self) {
        if !self.lan.online || !cfg!(feature = "gizlet-os") {
            return;
        }
        if let Some(port) = self.tls_port {
            let file = super::dnssd(port, &self.lan.identity.key());
            let path = Path::new(super::DNSSD);
            if path.parent().is_some_and(|dir| std::fs::create_dir_all(dir).is_ok()) && gizlet_base::write_atomic(path, file.as_bytes()).is_ok() {
                reload_resolved();
            }
        }
    }

    /// Tells gizlet.io the service is on and where, and reads the keys it signs
    /// tickets with.
    fn announce_online(self: &Arc<Self>) {
        if !self.lan.online {
            return;
        }
        self.spawn_report(LanSnapshot::current(), true);
    }

    fn spawn_report(self: &Arc<Self>, attempted: LanSnapshot, refresh_keys: bool) {
        if self.lan.reporting.swap(true, Ordering::AcqRel) {
            return;
        }
        let server = self.clone();
        std::thread::spawn(move || {
            struct Release<'a>(&'a AtomicBool);
            impl Drop for Release<'_> {
                fn drop(&mut self) {
                    self.0.store(false, Ordering::Release);
                }
            }
            let _release = Release(&server.lan.reporting);
            let device = Device::new(&server.prefix);
            let reported = device.report();
            server.lan.report.lock().unwrap().finish(BootInstant::now(), attempted, reported);
            if refresh_keys {
                server.refresh_keys(&device);
            }
        });
    }

    /// Stops announcing the service.
    fn withdraw(&self) {
        let _ = std::fs::remove_file(super::clients_path(&self.prefix));
        let _ = std::fs::remove_dir_all(super::disconnect_dir(&self.prefix));
        if self.lan.online && cfg!(feature = "gizlet-os") && std::fs::remove_file(super::DNSSD).is_ok() {
            reload_resolved();
        }
    }

    fn refresh_keys(&self, device: &Device) {
        match lan::refresh_keys(&self.prefix, device) {
            Ok(()) => *self.lan.keys.lock().unwrap() = TrustedKeys::load(&self.prefix),
            Err(gizlet_account::gizlet_io::Error::Offline) => {}
            Err(error) => eprintln!("gizlet remote: reading gizlet.io's ticket keys: {error}"),
        }
    }

    /// Every two seconds: whether to stop, the sessions and nonces that ran
    /// out, clients the Launcher disconnected, the list it reads, and what
    /// to tell gizlet.io.
    fn lan_tick(self: &Arc<Self>) -> Option<End> {
        let now = BootInstant::now();
        let lan = &self.lan;
        let device = Device::new(&self.prefix);
        let key = std::fs::read(Identity::path(&self.prefix)).ok();
        match device.account() {
            Some(account) if key.is_some() => {
                let mut view = lan.account.lock().unwrap();
                if !account.user_id.is_empty() {
                    view.user_id = account.user_id.clone();
                }
                view.label = account.label().to_string();
            }
            _ => {
                lan.sessions.lock().unwrap().clear();
                return Some(if lan.signed_out_on_site.load(Ordering::Acquire) { End::SignedOutOnSite } else { End::SignedOut });
            }
        }
        if key.as_deref() != Some(lan.saved.as_slice()) {
            return Some(End::KeyChanged);
        }
        let settings = RemoteSettings::load(&self.prefix);
        if !settings.enabled {
            return Some(End::SwitchedOff);
        }
        lan.browsers.store(settings.browsers, Ordering::Release);
        lan.nonces.lock().unwrap().expire(now);
        let mut sessions = lan.sessions.lock().unwrap();
        sessions.expire(now);
        if !settings.browsers && sessions.end_kind(ClientKind::Browser) {
            eprintln!("gizlet remote: Browser Access is off, so the browsers' sessions ended");
        }
        let gone = super::disconnect_dir(&self.prefix);
        for entry in std::fs::read_dir(&gone).into_iter().flatten().flatten() {
            let id = entry.file_name().to_string_lossy().into_owned();
            if sessions.end_id(&id) {
                eprintln!("gizlet remote: the handheld disconnected {id}");
            }
            let _ = std::fs::remove_file(entry.path());
        }
        if sessions.changed {
            sessions.changed = false;
            let path = super::clients_path(&self.prefix);
            if let Ok(bytes) = serde_json::to_vec(&json!({ "clients": sessions.list() })) {
                let _ = gizlet_base::write_atomic(&path, &bytes);
            }
        }
        drop(sessions);
        if !lan.online {
            return None;
        }
        // A new network, a hostname update (e.g. gizlet-hostname.service after boot/USB),
        // or a previous report that failed (e.g. transient DNS timeout or waiting for usb-relay):
        // retry until gizlet.io confirms the current hostname and addresses.
        let current = LanSnapshot::current();
        let should_report = !lan.reporting.load(Ordering::Acquire)
            && lan.report.lock().unwrap().should_report(now, &current);
        if should_report {
            self.spawn_report(current, false);
        }
        let since = now.saturating_duration_since(*lan.checked.lock().unwrap());
        let unknown = lan.account.lock().unwrap().user_id.is_empty();
        let due = since >= ACCOUNT_CHECK || (unknown && since >= ACCOUNT_RETRY);
        if due && !lan.checking.swap(true, Ordering::AcqRel) {
            *lan.checked.lock().unwrap() = now;
            let server = self.clone();
            std::thread::spawn(move || {
                let device = Device::new(&server.prefix);
                let before = device.account().is_some();
                if before && !device.check_account() {
                    server.lan.signed_out_on_site.store(true, Ordering::Release);
                } else {
                    if let Some(account) = device.account().filter(|a| !a.user_id.is_empty()) {
                        server.lan.account.lock().unwrap().user_id = account.user_id;
                    }
                    server.refresh_keys(&device);
                }
                server.lan.checking.store(false, Ordering::Release);
            });
        }
        None
    }

    fn library(&self) -> Library {
        Library::new(self.prefix.clone())
    }

    fn write_status(&self) -> Result<(), String> {
        let path = Status::path(&self.prefix);
        let status = Status { port: self.port, tls_port: self.tls_port, pid: std::process::id() };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        gizlet_base::write_atomic(&path, &serde_json::to_vec(&status).unwrap_or_default()).map_err(|e| format!("{}: {e}", path.display()))
    }

    fn remove_status(&self) {
        let path = Status::path(&self.prefix);
        let mine = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice::<Status>(&b).ok()).is_some_and(|s| s.pid == std::process::id());
        if mine {
            let _ = std::fs::remove_file(path);
        }
    }

    /// Tells the Launcher what changed, for its toast.
    fn notice(&self, event: NoticeEvent, name: &str) {
        let seq = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
        let notice = Notice { seq, event, name: name.to_string() };
        let path = Notice::path(&self.prefix);
        if let Ok(bytes) = serde_json::to_vec(&notice) {
            let _ = gizlet_base::write_atomic(&path, &bytes);
        }
    }

    /// The folders the page offers first: on Gizlet OS the home folder, the
    /// TF2 card while mounted, the current profile, the device's data and `/`.
    fn places(&self) -> Vec<serde_json::Value> {
        let mut places = Vec::new();
        if cfg!(feature = "gizlet-os") {
            places.push(json!({ "id": "home", "path": "/home" }));
            places.push(json!({ "id": "screenshots", "path": "/home/Screenshots" }));
            if let Some(tf1) = gizlet_packages::storage_v2::detect_tf1(&self.prefix) {
                places.push(json!({ "id": "tf1", "path": tf1.public_root }));
            }
            if let Some(card) = gizlet_packages::storage_v2::tf2_mount(&self.prefix).filter(|card| files::mounted(card)) {
                places.push(json!({ "id": "tf2", "path": card }));
            }
            places.push(json!({ "id": "profile", "path": gizlet_base::profiles::MOUNT }));
            places.push(json!({ "id": "device", "path": Path::new(gizlet_base::paths::system_data_root()).join("device") }));
        } else {
            let profile = self.library().profile().to_path_buf();
            places.push(json!({ "id": "home", "path": profile.join("home") }));
            places.push(json!({ "id": "screenshots", "path": profile.join("home/Screenshots") }));
            places.push(json!({ "id": "profile", "path": profile }));
            places.push(json!({ "id": "device", "path": self.prefix.join("device") }));
        }
        places.push(json!({ "id": "root", "path": "/" }));
        places
    }

    /// Answers a request; what it streams to a session stops when the session ends.
    async fn handle(self: Arc<Self>, request: Request<Incoming>, conn: Conn) -> Response<Body> {
        let session = self.session_of(request.headers(), conn);
        let ended = session.as_ref().map(|(_, s)| s.ended());
        let response = self.route(request, conn, session).await;
        match ended {
            Some(ended) => response.map(|body| until_ended(body, ended)),
            None => response,
        }
    }

    async fn route(self: Arc<Self>, request: Request<Incoming>, conn: Conn, session: Option<(String, lan::Session)>) -> Response<Body> {
        let host = request.headers().get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("").to_string();
        if !trusted_host(&host, &gizlet_base::machine::hostname()) {
            return after_body(request, json_response(StatusCode::MISDIRECTED_REQUEST, json!({ "code": "host", "message": "open the handheld at its address or NAME.local" }))).await;
        }
        let path = request.uri().path().to_string();
        let method = request.method().clone();
        match (&method, path.as_str()) {
            (&Method::GET, "/" | "/index.html") => {
                if conn.tls {
                    // Browsers sign in over HTTP; HTTPS is for computers.
                    let port = if self.port == 80 { String::new() } else { format!(":{}", self.port) };
                    return redirect(StatusCode::TEMPORARY_REDIRECT, &format!("http://{}{port}/", host_without_port(&host)));
                }
                return if session.is_some() { page(INDEX, "text/html; charset=utf-8") } else { self.gate(request.headers()) };
            }
            (&Method::GET, "/app.js") => return page(SCRIPT, "text/javascript; charset=utf-8"),
            (&Method::GET, "/style.css") => return page(STYLE, "text/css; charset=utf-8"),
            (&Method::GET, "/lan.js") => return page(LAN_SCRIPT, "text/javascript; charset=utf-8"),
            (&Method::GET, "/lan/callback") => return page(CALLBACK, "text/html; charset=utf-8"),
            _ => {}
        }
        if path.starts_with("/lan/") {
            return self.lan_request(request, conn, &host, session).await;
        }
        if !path.starts_with("/api/") {
            return fs_error(&FsError::NotFound("no such page".into()));
        }
        if session.is_none() {
            return after_body(request, refused(Refused::Unauthorized)).await;
        }
        if !matches!(method, Method::GET | Method::HEAD) && !same_origin(request.headers(), conn.scheme()) {
            return after_body(request, fs_error(&FsError::Forbidden("requests that change something must come from the handheld's own page".into()))).await;
        }
        let client = request.headers().get("x-gizlet-client").and_then(|v| v.to_str().ok()).and_then(|v| u64::from_str_radix(v.trim(), 16).ok()).unwrap_or(0);
        let query = Query::parse(request.uri().query().unwrap_or(""));
        let segments: Vec<String> = path["/api/".len()..].split('/').map(decode).collect();
        let segments: Vec<&str> = segments.iter().map(String::as_str).collect();
        match (&method, segments.as_slice()) {
            (&Method::GET, ["info"]) => self.info().await,
            (&Method::GET, ["list"]) => self.list(&query).await,
            (&Method::GET, ["file"]) => self.download(&query, request.headers()).await,
            (&Method::GET, ["zip"]) => self.zip(&query).await,
            (&Method::POST, ["uploads"]) => self.start_upload(request, client).await,
            (_, ["uploads", id]) => {
                let id = id.to_string();
                self.upload(request, &id, client).await
            }
            (&Method::POST, ["mkdir"]) => self.mkdir(request).await,
            (&Method::POST, ["rename"]) => self.rename(request).await,
            (&Method::POST, ["delete"]) => self.delete(request).await,
            (&Method::GET, ["apps"]) => {
                let server = self.clone();
                outcome(blocking(move || Ok(programs::list(&server.library()))).await)
            }
            (&Method::POST, ["install"]) => self.install(request).await,
            (&Method::POST, ["apps", id, op @ ("uninstall" | "start")]) => {
                let (id, op) = (id.to_string(), op.to_string());
                self.program(&id, &op).await
            }
            (&Method::POST, ["services", id, op]) => {
                let (id, op) = (id.to_string(), op.to_string());
                let server = self.clone();
                failed(blocking(move || {
                    let _job = server.jobs.lock().unwrap();
                    Ok(programs::service(&server.library(), &id, &op))
                }).await)
            }
            (&Method::POST, ["system", what @ ("runtime" | "launcher")]) => {
                let what = what.to_string();
                self.update(request, &what).await
            }
            (&Method::POST, ["system", what @ ("restart-launcher" | "reboot")]) => self.power(what),
            (&Method::GET, ["diagnostics"]) => self.diagnostics(&query).await,
            (&Method::POST, ["diagnostics", "save"]) => self.save_diagnostics().await,
            (&Method::GET, ["screenshots"]) => self.screenshots().await,
            (&Method::GET, ["screenshots", "zip"]) => self.screenshots_zip(&query).await,
            (&Method::POST, ["screenshots", "capture"]) => self.capture_screenshot().await,
            (&Method::GET, ["logs"]) => self.logs(&query),
            _ => fs_error(&FsError::NotFound("no such request".into())),
        }
    }

    /// The session a request carries, if it is one for how it came: a
    /// computer's bearer token over HTTPS, a browser's cookie over HTTP.
    fn session_of(&self, headers: &HeaderMap, conn: Conn) -> Option<(String, lan::Session)> {
        if !conn.tls && !self.lan.browsers.load(Ordering::Acquire) {
            return None;
        }
        let token = if conn.tls {
            headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer ")).map(str::trim)
        } else {
            headers.get_all(header::COOKIE).iter().filter_map(|v| v.to_str().ok()).find_map(|v| lan::cookie(v, lan::SESSION_COOKIE))
        }?;
        let session = self.lan.sessions.lock().unwrap().check(token, conn.kind(), &conn.peer.to_string(), BootInstant::now())?;
        Some((token.to_string(), session))
    }

    /// `/lan/...`: nonces, signing in with a ticket, who is signed in, signing out.
    async fn lan_request(self: &Arc<Self>, request: Request<Incoming>, conn: Conn, host: &str, session: Option<(String, lan::Session)>) -> Response<Body> {
        let path = request.uri().path().to_string();
        let method = request.method().clone();
        if !matches!(method, Method::GET | Method::HEAD) && !same_origin(request.headers(), conn.scheme()) {
            return after_body(request, fs_error(&FsError::Forbidden("requests that change something must come from the handheld's own page".into()))).await;
        }
        match (&method, path.as_str()) {
            (&Method::GET, "/lan/v1/challenge") => {
                let nonce = self.lan.nonces.lock().unwrap().issue(&conn.peer.to_string(), BootInstant::now());
                json_response(StatusCode::OK, json!({ "nonce": nonce }))
            }
            (&Method::GET, "/lan/v1/login") if !conn.tls => redirect(StatusCode::SEE_OTHER, "/"),
            (&Method::POST, "/lan/v1/login") if !conn.tls && !self.lan.browsers.load(Ordering::Acquire) => {
                after_body(request, json_response(StatusCode::FORBIDDEN, json!({ "code": Refused::BrowsersOff.code(), "message": Refused::BrowsersOff.message() }))).await
            }
            (&Method::POST, "/lan/v1/login") if !conn.tls => {
                // The browser confirms on gizlet.io, which sends it back to /lan/callback with a ticket.
                let nonce = self.lan.nonces.lock().unwrap().issue(&conn.peer.to_string(), BootInstant::now());
                let back = format!("http://{}", host.trim().to_ascii_lowercase());
                let query = form(&[("k", &self.lan.identity.key()), ("n", &nonce), ("r", &back)]);
                let mut response = redirect(StatusCode::SEE_OTHER, &format!("{}/device/lan?{query}", self.lan.site));
                set_cookie(&mut response, &format!("{}={nonce}; HttpOnly; SameSite=Lax; Path=/; Max-Age={}", lan::PENDING_COOKIE, lan::NONCE_LIFE.as_secs()));
                response
            }
            (&Method::POST, "/lan/v1/session") => {
                #[derive(Deserialize)]
                struct SignIn {
                    ticket: String,
                }
                let pending = request.headers().get_all(header::COOKIE).iter().filter_map(|v| v.to_str().ok()).find_map(|v| lan::cookie(v, lan::PENDING_COOKIE)).map(str::to_string);
                let agent = request.headers().get(header::USER_AGENT).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
                let body: SignIn = match read_json(request, 16 * 1024).await {
                    Ok(body) => body,
                    Err(response) => return response,
                };
                match self.sign_in(&body.ticket, conn, pending.as_deref(), &agent) {
                    Ok((token, label)) => {
                        eprintln!("gizlet remote: {label} connected from {}", conn.peer);
                        self.notice(NoticeEvent::Connected, &label);
                        let expires = lan::SESSION_LIFE.as_secs();
                        if conn.tls {
                            return json_response(StatusCode::OK, json!({ "token": token, "expires_in": expires }));
                        }
                        let mut response = json_response(StatusCode::OK, json!({ "expires_in": expires }));
                        set_cookie(&mut response, &format!("{}={token}; HttpOnly; SameSite=Strict; Path=/; Max-Age={expires}", lan::SESSION_COOKIE));
                        set_cookie(&mut response, &format!("{}=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0", lan::PENDING_COOKIE));
                        response
                    }
                    Err(why) => {
                        eprintln!("gizlet remote: refused a ticket from {}: {}", conn.peer, why.code());
                        refused(why)
                    }
                }
            }
            (&Method::GET, "/lan/v1/me") => {
                let Some((token, session)) = session else { return refused(Refused::Unauthorized) };
                let left = self.lan.sessions.lock().unwrap().left(&token, BootInstant::now());
                let account = self.lan.account.lock().unwrap().label.clone();
                json_response(StatusCode::OK, json!({ "client": session.client, "account": account, "expires_in": left.as_secs() }))
            }
            (&Method::DELETE, "/lan/v1/session") => {
                let Some((token, _)) = session else { return refused(Refused::Unauthorized) };
                self.lan.sessions.lock().unwrap().end(&token);
                let mut response = empty(StatusCode::NO_CONTENT);
                if !conn.tls {
                    set_cookie(&mut response, &format!("{}=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0", lan::SESSION_COOKIE));
                }
                response
            }
            _ => fs_error(&FsError::NotFound("no such request".into())),
        }
    }

    /// Checks a ticket and opens a session for it: its token, and how the handheld lists the client.
    fn sign_in(&self, ticket: &str, conn: Conn, pending: Option<&str>, agent: &str) -> Result<(String, String), Refused> {
        let lan = &self.lan;
        if !conn.tls && !lan.browsers.load(Ordering::Acquire) {
            return Err(Refused::BrowsersOff);
        }
        let ticket = lan::read_ticket(ticket, &lan.keys.lock().unwrap())?;
        if ticket.aud != lan.identity.key() {
            return Err(Refused::Audience);
        }
        let user = lan.account.lock().unwrap().user_id.clone();
        if user.is_empty() {
            return Err(Refused::Unknown);
        }
        if ticket.sub != user {
            return Err(Refused::Account);
        }
        let now = BootInstant::now();
        if !lan.nonces.lock().unwrap().take(&ticket.nonce, &conn.peer.to_string(), now) {
            return Err(Refused::Nonce);
        }
        if ticket.client.kind != conn.kind() || (!conn.tls && pending != Some(ticket.nonce.as_str())) {
            return Err(Refused::Client);
        }
        let mut client = ticket.client;
        if client.name.is_empty() {
            client.name = if conn.tls { conn.peer.to_string() } else { lan::browser_name(agent).to_string() };
        }
        let address = conn.peer.to_string();
        let label = lan::ClientInfo { id: String::new(), kind: client.kind, name: client.name.clone(), address: address.clone(), since: 0, last: 0 }.label();
        let token = lan.sessions.lock().unwrap().open(client, &address, now);
        Ok((token, label))
    }

    /// The page a browser without a session gets: who the handheld is, and
    /// a button that signs in through gizlet.io, or while Browser Access is
    /// off, where to turn it on. Nothing of the account.
    fn gate(&self, headers: &HeaderMap) -> Response<Body> {
        let browsers = self.lan.browsers.load(Ordering::Acquire);
        let zh = headers.get(header::ACCEPT_LANGUAGE).and_then(|v| v.to_str().ok()).is_some_and(|v| v.trim_start().to_ascii_lowercase().starts_with("zh"));
        let host = gizlet_base::machine::hostname();
        let device = [gizlet_base::machine::model().unwrap_or_default(), host.trim().to_string()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
        let words: [(&str, &str); 6] = match (zh, browsers) {
            (true, true) => [
                ("lang", "zh-CN"),
                ("title", "登录后访问这台掌机"),
                ("heading", "登录后访问这台掌机"),
                ("body", "这台掌机只对它登录的 Gizlet 账号开放。"),
                ("button", "用 Gizlet 账号登录"),
                ("foot", "登录在 gizlet.io 上完成，掌机不会接触你的密码。"),
            ],
            (false, true) => [
                ("lang", "en"),
                ("title", "Sign in to use this handheld"),
                ("heading", "Sign in to use this handheld"),
                ("body", "This handheld is open only to the Gizlet account it's signed in to."),
                ("button", "Sign In with Gizlet"),
                ("foot", "You sign in on gizlet.io; the handheld never sees your password."),
            ],
            (true, false) => [
                ("lang", "zh-CN"),
                ("title", "浏览器访问已关闭"),
                ("heading", "浏览器访问已关闭"),
                ("body", "在掌机的 设置 → 远程连接 里打开「浏览器访问」，再刷新这个页面。"),
                ("button", ""),
                ("foot", "macOS 和 Windows 版 Gizlet 不需要它，会自己找到这台掌机。"),
            ],
            (false, false) => [
                ("lang", "en"),
                ("title", "Browser Access is off"),
                ("heading", "Browser Access is off"),
                ("body", "Turn on Browser Access in the handheld's Settings → Remote Connection, then reload this page."),
                ("button", ""),
                ("foot", "The macOS and Windows Gizlet apps don't need it: they find this handheld on their own."),
            ],
        };
        let action = if browsers {
            format!(r#"<form method="post" action="/lan/v1/login"><button type="submit" class="fbtn pri big">{}</button></form>"#, escape(words[4].1))
        } else {
            String::new()
        };
        let mut html = GATE.replace("{{device}}", &escape(&device)).replace("{{action}}", &action);
        for (key, value) in words {
            html = html.replace(&format!("{{{{{key}}}}}"), &escape(value));
        }
        let mut response = page_owned(html, "text/html; charset=utf-8");
        // The sign-in form goes on to the official site.
        let site = if self.lan.site.bytes().all(|b| b.is_ascii_graphic() && b != b';' && b != b',') { self.lan.site.as_str() } else { "" };
        let csp = format!("default-src 'self'; img-src 'self' data:; style-src 'self' 'unsafe-inline'; object-src 'none'; base-uri 'none'; form-action 'self' {site}; frame-ancestors 'none'");
        if let Ok(value) = HeaderValue::from_str(&csp) {
            response.headers_mut().insert(header::CONTENT_SECURITY_POLICY, value);
        }
        response
    }

    async fn info(self: &Arc<Self>) -> Response<Body> {
        let server = self.clone();
        outcome(blocking(move || {
            let hostname = gizlet_base::machine::hostname();
            let status = Status { port: server.port, tls_port: server.tls_port, pid: std::process::id() };
            let (urls, local) = super::urls(&status, &hostname);
            Ok(json!({
                "device": hostname,
                "urls": urls,
                "local": local,
                "places": server.places(),
                "uploads": super::uploads_dir(&server.prefix),
                "system": system::info(&server.prefix, gizlet_packages::storage_v2::tf2_mount(&server.prefix).as_deref()),
            }))
        }).await)
    }

    async fn list(&self, query: &Query) -> Response<Body> {
        let root = self.root.clone();
        let path = query.get("path").to_string();
        outcome(blocking(move || {
            let parts = files::split(&path)?;
            let dir = root.open_dir(&parts)?;
            let entries = files::list(dir.as_raw_fd()).map_err(|e| FsError::from_io(e, &files::shown(&parts)))?;
            let space = files::space_of(dir.as_raw_fd()).ok();
            let mut out = json!({ "path": files::shown(&parts), "entries": entries });
            if let Some(space) = space {
                let reserve = root.reserve_for(space.dev);
                out["fs"] = json!(space.kind.label());
                out["free"] = json!(space.free.saturating_sub(reserve));
                out["total"] = json!(space.total);
                if let Some(max) = space.kind.max_file() {
                    out["max_file"] = json!(max);
                }
            }
            // A folder on a read-only filesystem, such as the base system.
            out["readonly"] = json!(read_only(dir.as_raw_fd()));
            Ok(out)
        }).await)
    }

    async fn download(self: &Arc<Self>, query: &Query, headers: &HeaderMap) -> Response<Body> {
        let parts = match files::split(query.get("path")) {
            Ok(parts) if !parts.is_empty() => parts,
            Ok(_) => return fs_error(&FsError::Invalid("no file named".into())),
            Err(e) => return fs_error(&e),
        };
        let opened = blocking({
            let (root, parts) = (self.root.clone(), parts.clone());
            move || root.open_file(&parts)
        })
        .await;
        let (mut file, stat) = match opened {
            Ok(opened) => opened,
            Err(e) => return fs_error(&e),
        };
        let name = parts.last().cloned().unwrap_or_default();
        let inline = query.get("inline") == "1";
        // `/proc` and `/sys` files report 0 or 4096 bytes whatever they hold: read whole, served as read.
        if files::size_unknown(&file, &stat) {
            let shown = files::shown(&parts);
            let data = match blocking(move || files::read_whole(&mut file).map_err(|e| FsError::from_io(e, &shown))).await {
                Ok(data) => data,
                Err(e) => return fs_error(&e),
            };
            let mut response = Response::new(full(data));
            let h = response.headers_mut();
            h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
            h.insert(header::CONTENT_TYPE, HeaderValue::from_static(if inline { media_type(&name) } else { "application/octet-stream" }));
            h.insert(header::CONTENT_DISPOSITION, disposition(if inline { "inline" } else { "attachment" }, &name));
            h.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static("sandbox; default-src 'none'; img-src 'self'; media-src 'self'; style-src 'unsafe-inline'"));
            return response;
        }
        let size = stat.size;
        let range = headers.get(header::RANGE).and_then(|r| r.to_str().ok()).map(|r| parse_range(r, size));
        let (start, end, status) = match range {
            None => (0, size, StatusCode::OK),
            Some(Some((start, end))) => (start, end, StatusCode::PARTIAL_CONTENT),
            Some(None) => {
                let mut response = empty(StatusCode::RANGE_NOT_SATISFIABLE);
                response.headers_mut().insert(header::CONTENT_RANGE, HeaderValue::from_str(&format!("bytes */{size}")).unwrap());
                return response;
            }
        };
        let (tx, rx) = tokio::sync::mpsc::channel::<Bytes>(4);
        let busy = self.awake.hold();
        std::thread::spawn(move || {
            let mut offset = start;
            let mut buf = vec![0u8; READ_BLOCK];
            while offset < end {
                let want = buf.len().min((end - offset) as usize);
                let n = match file.read_at(&mut buf[..want], offset) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => n,
                };
                if tx.blocking_send(Bytes::copy_from_slice(&buf[..n])).is_err() {
                    break;
                }
                offset += n as u64;
            }
            drop(busy);
        });
        let mut response = stream_response(status, rx);
        let h = response.headers_mut();
        h.insert(header::CONTENT_LENGTH, HeaderValue::from(end - start));
        h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        if status == StatusCode::PARTIAL_CONTENT {
            h.insert(header::CONTENT_RANGE, HeaderValue::from_str(&format!("bytes {start}-{}/{size}", end - 1)).unwrap());
        }
        let kind = if inline { media_type(&name) } else { "application/octet-stream" };
        h.insert(header::CONTENT_TYPE, HeaderValue::from_static(kind));
        h.insert(header::CONTENT_DISPOSITION, disposition(if inline { "inline" } else { "attachment" }, &name));
        // A file opened in the browser runs nothing in the page's origin.
        h.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static("sandbox; default-src 'none'; img-src 'self'; media-src 'self'; style-src 'unsafe-inline'"));
        response
    }

    async fn zip(self: &Arc<Self>, query: &Query) -> Response<Body> {
        let mut items = Vec::new();
        for p in query.all("p") {
            match files::split(p) {
                Ok(parts) if !parts.is_empty() => items.push(parts),
                Ok(_) => return fs_error(&FsError::Forbidden("/ cannot be downloaded whole".into())),
                Err(e) => return fs_error(&e),
            }
        }
        if items.is_empty() {
            return fs_error(&FsError::Invalid("nothing chosen".into()));
        }
        // Everything is checked before the archive starts.
        let checked = blocking({
            let (root, items) = (self.root.clone(), items.clone());
            move || {
                for parts in &items {
                    let (name, folder) = parts.split_last().unwrap();
                    let dir = root.open_dir(folder)?;
                    let stat = files::stat_follow(dir.as_raw_fd(), name).map_err(|e| FsError::from_io(e, &files::shown(parts)))?;
                    if !stat.dir && !stat.file {
                        return Err(FsError::Forbidden(format!("{} is not a folder or a regular file", files::shown(parts))));
                    }
                }
                Ok(())
            }
        })
        .await;
        if let Err(e) = checked {
            return fs_error(&e);
        }
        let mut name = query.get("name").trim().to_string();
        if name.is_empty() || name.contains('/') {
            name = if items.len() == 1 { items[0].last().unwrap().clone() } else { "gizlet".into() };
        }
        let file_name = format!("{name}.zip");
        let (tx, rx) = tokio::sync::mpsc::channel::<Bytes>(4);
        let root = self.root.clone();
        let awake = self.awake.clone();
        let busy = self.awake.hold();
        std::thread::spawn(move || {
            let mut report = |_: u64| awake.touch();
            let mut zip = ZipWriter::new(Channel::new(tx));
            let mut result = Ok(());
            for parts in &items {
                let (name, folder) = parts.split_last().unwrap();
                result = root.open_dir(folder).map_err(|e| std::io::Error::other(e.message().to_string()))
                    .and_then(|dir| add_tree(&mut zip, dir.as_raw_fd(), name, name, &mut report));
                if result.is_err() {
                    break;
                }
            }
            if result.is_ok() {
                let _ = zip.finish();
            }
            drop(busy);
        });
        let mut response = stream_response(StatusCode::OK, rx);
        let h = response.headers_mut();
        h.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/zip"));
        h.insert(header::CONTENT_DISPOSITION, disposition("attachment", &file_name));
        response
    }

    async fn start_upload(self: &Arc<Self>, request: Request<Incoming>, client: u64) -> Response<Body> {
        #[derive(Deserialize)]
        struct Start {
            path: String,
            size: u64,
            #[serde(default)]
            replace: bool,
            /// What the page calls this upload, to find it again when it asks twice.
            #[serde(default)]
            token: String,
        }
        let start: Start = match read_json(request, 64 * 1024).await {
            Ok(start) => start,
            Err(response) => return response,
        };
        let server = self.clone();
        let created = blocking(move || server.uploads.create(&server.root, &start.path, start.size, start.replace, client, &start.token)).await;
        let created = match created {
            Ok(created) => created,
            Err(e) => return fs_error(&e),
        };
        self.awake.touch();
        let upload = &created.upload;
        if created.done {
            return json_response(StatusCode::CREATED, json!({ "id": upload.id, "path": upload.path, "offset": 0, "done": true }));
        }
        json_response(StatusCode::CREATED, json!({ "id": upload.id, "path": upload.path, "offset": upload.offset() }))
    }

    async fn upload(self: &Arc<Self>, request: Request<Incoming>, id: &str, client: u64) -> Response<Body> {
        let Some(upload) = self.uploads.get(id).filter(|u| u.client == client) else {
            // The reply to the last chunk may have been lost: a finished upload still says so.
            return match (self.uploads.completed(id, client), request.method()) {
                (Some(size), &Method::GET | &Method::PUT) => json_response(StatusCode::OK, json!({ "offset": size, "done": true })),
                (Some(_), &Method::DELETE) => empty(StatusCode::NO_CONTENT),
                _ => fs_error(&FsError::NotFound("no such upload".into())),
            };
        };
        match *request.method() {
            Method::GET => {
                upload.touch();
                json_response(StatusCode::OK, json!({ "offset": upload.offset() }))
            }
            Method::DELETE => {
                self.uploads.cancel(id);
                empty(StatusCode::NO_CONTENT)
            }
            Method::PUT => {
                let range = request.headers().get(header::CONTENT_RANGE).and_then(|v| v.to_str().ok()).and_then(parse_content_range);
                let Some((start, end, total)) = range else {
                    return fs_error(&FsError::Invalid("Content-Range: bytes START-END/TOTAL is required".into()));
                };
                if total != upload.size || end < start || end >= total || end - start + 1 > CHUNK {
                    return fs_error(&FsError::Invalid("the chunk does not fit the upload".into()));
                }
                let length = end - start + 1;
                let busy = self.awake.hold();
                let (awake, arriving) = (self.awake.clone(), upload.clone());
                let data = match read_body(request.into_body(), length, move |_| {
                    awake.touch();
                    arriving.touch();
                }).await {
                    Some(data) => data,
                    None => return fs_error(&FsError::Invalid("the chunk did not arrive whole".into())),
                };
                let written = upload.write(start, data).await;
                drop(busy);
                match written {
                    Ok((offset, done)) => {
                        if done {
                            self.uploads.finished(id);
                            json_response(StatusCode::OK, json!({ "offset": offset, "done": true }))
                        } else {
                            json_response(StatusCode::OK, json!({ "offset": offset }))
                        }
                    }
                    Err(WriteError::Offset(offset)) => json_response(StatusCode::CONFLICT, json!({ "code": "offset", "message": "the upload is elsewhere", "offset": offset })),
                    Err(WriteError::Fs(e)) => {
                        // A full card or a name taken in the meantime will not get better.
                        if matches!(e, FsError::Space(_) | FsError::Exists(_) | FsError::TooLarge(_) | FsError::Forbidden(_)) {
                            self.uploads.cancel(id);
                        }
                        fs_error(&e)
                    }
                }
            }
            _ => fs_error(&FsError::NotFound("no such request".into())),
        }
    }

    async fn mkdir(&self, request: Request<Incoming>) -> Response<Body> {
        #[derive(Deserialize)]
        struct Mkdir {
            path: String,
        }
        let body: Mkdir = match read_json(request, 64 * 1024).await {
            Ok(body) => body,
            Err(response) => return response,
        };
        let root = self.root.clone();
        let result = blocking(move || {
            let parts = files::split(&body.path)?;
            let (name, folder) = parts.split_last().ok_or_else(|| FsError::Exists("/ already exists".into()))?;
            let dir = root.open_dir_write(folder)?;
            let kind = files::space_of(dir.as_raw_fd()).map(|s| s.kind).unwrap_or(files::FsKind::Other);
            files::check_name(kind, name)?;
            if files::stat_at(dir.as_raw_fd(), name).is_ok() {
                return Err(FsError::Exists(format!("{} already exists", files::shown(&parts))));
            }
            files::mkdir_at(dir.as_raw_fd(), name).map_err(|e| FsError::from_io(e, &files::shown(&parts)))
        })
        .await;
        match result {
            Ok(()) => json_response(StatusCode::CREATED, json!({})),
            Err(e) => fs_error(&e),
        }
    }

    async fn rename(&self, request: Request<Incoming>) -> Response<Body> {
        #[derive(Deserialize)]
        struct Rename {
            path: String,
            name: String,
        }
        let body: Rename = match read_json(request, 64 * 1024).await {
            Ok(body) => body,
            Err(response) => return response,
        };
        let root = self.root.clone();
        let result = blocking(move || {
            let parts = files::split(&body.path)?;
            let (old, folder) = parts.split_last().ok_or_else(|| FsError::Forbidden("/ cannot be renamed".into()))?;
            let what = files::shown(&parts);
            if old.ends_with(files::PART_SUFFIX) {
                return Err(FsError::NotFound(format!("{what} does not exist")));
            }
            let dir = root.open_dir_write(folder)?;
            let kind = files::space_of(dir.as_raw_fd()).map(|s| s.kind).unwrap_or(files::FsKind::Other);
            files::check_name(kind, &body.name)?;
            if *old == body.name {
                return Ok(());
            }
            files::rename_entry(dir.as_raw_fd(), old, &body.name, &what)
        })
        .await;
        match result {
            Ok(()) => json_response(StatusCode::OK, json!({})),
            Err(e) => fs_error(&e),
        }
    }

    async fn delete(&self, request: Request<Incoming>) -> Response<Body> {
        #[derive(Deserialize)]
        struct Delete {
            paths: Vec<String>,
        }
        let body: Delete = match read_json(request, 1 << 20).await {
            Ok(body) => body,
            Err(response) => return response,
        };
        let root = self.root.clone();
        let result = blocking(move || {
            let mut deleted = 0;
            for path in &body.paths {
                let parts = files::split(path)?;
                let (name, folder) = parts.split_last().ok_or_else(|| FsError::Forbidden("/ cannot be deleted".into()))?;
                let dir = root.open_dir_write(folder)?;
                files::remove(dir.as_raw_fd(), name).map_err(|e| match e.raw_os_error() {
                    Some(libc::EBUSY) => FsError::Forbidden(format!("{} is on another filesystem mounted there: delete what is inside it instead", files::shown(&parts))),
                    _ => FsError::from_io(e, &files::shown(&parts)),
                })?;
                deleted += 1;
            }
            Ok(deleted)
        })
        .await;
        match result {
            Ok(deleted) => json_response(StatusCode::OK, json!({ "deleted": deleted })),
            Err(e) => fs_error(&e),
        }
    }

    /// Reads `{"path": "/..."}`: a file on the handheld to install or apply.
    async fn file_to_use(&self, request: Request<Incoming>) -> Result<PathBuf, Response<Body>> {
        #[derive(Deserialize)]
        struct Use {
            path: String,
        }
        let body: Use = read_json(request, 64 * 1024).await?;
        self.existing_file(&body.path).await
    }

    /// `path`, a file on the handheld, as a path, once it is there and may be read.
    async fn existing_file(&self, path: &str) -> Result<PathBuf, Response<Body>> {
        let parts = files::split(path).map_err(|e| fs_error(&e))?;
        let root = self.root.clone();
        let checked = blocking({
            let parts = parts.clone();
            move || root.open_file(&parts).map(|_| ())
        }).await;
        checked.map_err(|e| fs_error(&e))?;
        Ok(Path::new("/").join(parts.join("/")))
    }

    /// Deletes `file` (and any companion `.gzla` archives beside it) if it was uploaded only
    /// to be installed, with the folder of its own the page put it in.
    fn used(&self, file: &Path) {
        clean_used_upload(&super::uploads_dir(&self.prefix), file, &[]);
    }

    fn used_with_companions(&self, file: &Path, companions: &[PathBuf]) {
        clean_used_upload(&super::uploads_dir(&self.prefix), file, companions);
    }

    /// Reads `{"path": "/...", "origin": {...}}`: a package on the handheld to install, which
    /// replaces what has its ID, wherever that came from, and keeps every profile's saves. With
    /// `origin`, the Store release a desktop Launcher downloaded it as (an entry of
    /// `origins.json`), the Store records that as where it came from, over any earlier record;
    /// without, it installs as a file and the record goes. The answer says `origin_recorded`.
    async fn install(self: &Arc<Self>, request: Request<Incoming>) -> Response<Body> {
        #[derive(Deserialize)]
        struct Install {
            path: String,
            #[serde(default)]
            origin: Option<FileOrigin>,
        }
        let body: Install = match read_json(request, 64 * 1024).await {
            Ok(body) => body,
            Err(response) => return response,
        };
        let file = match self.existing_file(&body.path).await {
            Ok(file) => file,
            Err(response) => return response,
        };
        let server = self.clone();
        let origin = body.origin;
        let recorded = origin.is_some();
        let result = blocking(move || {
            let _busy = server.awake.hold();
            let _job = server.jobs.lock().unwrap();
            let companions = companion_assets(&file);
            let result = programs::install(&server.library(), &file, origin.as_ref());
            server.used_with_companions(&file, &companions);
            Ok(result)
        }).await;
        match result {
            Ok(Ok(installed)) => {
                let event = if installed.updated { NoticeEvent::Updated } else { NoticeEvent::Installed };
                self.notice(event, &installed.name);
                eprintln!("gizlet remote: installed {} {}", installed.id, installed.version);
                json_response(StatusCode::OK, json!({
                    "id": installed.id,
                    "name": installed.name,
                    "version": installed.version,
                    "kind": gizlet_packages::apps::kind_word(installed.kind),
                    "updated": installed.updated,
                    "origin_recorded": recorded,
                }))
            }
            Ok(Err(message)) => failure(&message),
            Err(e) => fs_error(&e),
        }
    }

    async fn program(self: &Arc<Self>, id: &str, op: &str) -> Response<Body> {
        let server = self.clone();
        let (id, op) = (id.to_string(), op.to_string());
        let result = blocking(move || {
            let library = server.library();
            Ok(if op == "start" {
                programs::start(&library, &id).map(|()| None)
            } else {
                let _job = server.jobs.lock().unwrap();
                programs::uninstall(&library, &id).map(Some)
            })
        }).await;
        match result {
            Ok(Ok(Some(name))) => {
                self.notice(NoticeEvent::Uninstalled, &name);
                json_response(StatusCode::OK, json!({ "removed": name }))
            }
            Ok(Ok(None)) => json_response(StatusCode::OK, json!({})),
            Ok(Err(message)) => failure(&message),
            Err(e) => fs_error(&e),
        }
    }

    async fn update(self: &Arc<Self>, request: Request<Incoming>, what: &str) -> Response<Body> {
        let file = match self.file_to_use(request).await {
            Ok(file) => file,
            Err(response) => return response,
        };
        let server = self.clone();
        let runtime = what == "runtime";
        let result = blocking(move || {
            let _busy = server.awake.hold();
            let _job = server.jobs.lock().unwrap();
            let result = if runtime { system::reload_runtime(&file) } else { system::update_launcher(&file) };
            server.used(&file);
            Ok(result)
        }).await;
        match result {
            Ok(Ok(output)) => {
                eprintln!("gizlet remote: {output}");
                let event = if runtime { NoticeEvent::Runtime } else { NoticeEvent::Launcher };
                let version = output.split_whitespace().find(|w| w.starts_with(|c: char| c.is_ascii_digit()) && w.contains('.')).unwrap_or("").trim_end_matches('.');
                self.notice(event, version);
                json_response(StatusCode::OK, json!({ "output": output }))
            }
            Ok(Err(message)) => failure(&message),
            Err(e) => fs_error(&e),
        }
    }

    /// Restarts the Launcher or the handheld once the answer has gone out.
    fn power(&self, what: &str) -> Response<Body> {
        if !cfg!(feature = "gizlet-os") {
            return failure("this works on Gizlet OS");
        }
        let reboot = what == "reboot";
        eprintln!("gizlet remote: {}", if reboot { "rebooting" } else { "restarting the Launcher" });
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            let result = if reboot { system::reboot() } else { system::restart_launcher() };
            if let Err(error) = result {
                eprintln!("gizlet remote: {error}");
            }
        });
        json_response(StatusCode::ACCEPTED, json!({}))
    }

    /// Collects the full privacy-redacted hardware, boot, and sleep diagnostics report.
    async fn diagnostics(self: &Arc<Self>, query: &Query) -> Response<Body> {
        let prefix = self.prefix.clone();
        let format_text = query.get("format") == "text" || query.get("download") == "1";
        let download = query.get("download") == "1";
        let collected = blocking(move || {
            let report = gizlet_diagnostics::report::collect_live(&prefix);
            let text = report.render_text();
            Ok((report, text))
        })
        .await;
        let (report, text) = match collected {
            Ok(pair) => pair,
            Err(e) => return fs_error(&e),
        };
        if format_text {
            let mut response = Response::new(full(text.into_bytes()));
            let h = response.headers_mut();
            h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
            h.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static("sandbox; default-src 'none'"));
            h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain; charset=utf-8"));
            if download {
                let host: String = gizlet_base::machine::hostname()
                    .chars()
                    .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '-' })
                    .collect();
                let name = if host.is_empty() {
                    "gizlet-diagnostics.txt".to_string()
                } else {
                    format!("gizlet-diagnostics-{host}.txt")
                };
                h.insert(header::CONTENT_DISPOSITION, disposition("attachment", &name));
            }
            return response;
        }
        let summary = json!({
            "captured_at_utc": report.meta.captured_at_utc,
            "board": report.board.detected,
            "dt_model": report.board.dt_model,
            "uboot_dtb": report.uboot.gizlet_dtb,
            "uboot_hwrev": report.uboot.hwrev,
            "uboot_selection": report.uboot.gizlet_selection,
            "dsi_probe": report.display.dsi_probe.first(),
            "pmic_id": report.power.pmic_id,
            "sleep": report.sleep_summary_line(),
            "failed_units": report.connectivity.failed_units,
        });
        json_response(StatusCode::OK, json!({
            "summary": summary,
            "report": report,
            "text": text,
        }))
    }

    /// Saves a full diagnostics snapshot to `/data/device/diagnostics/` and `GIZLETBOOT/diagnostics/`.
    async fn save_diagnostics(self: &Arc<Self>) -> Response<Body> {
        let prefix = self.prefix.clone();
        let result = blocking(move || {
            let report = gizlet_diagnostics::report::collect_live(&prefix);
            let saved = gizlet_diagnostics::report::save_snapshot(&report, &prefix, None)
                .map_err(|e| FsError::from_io(e, "diagnostics snapshot"))?;
            Ok(json!({ "saved": saved }))
        })
        .await;
        outcome(result)
    }

    async fn screenshots(self: &Arc<Self>) -> Response<Body> {
        let prefix = self.prefix.clone();
        let result = blocking(move || {
            let profile_dir = gizlet_base::profiles::Profiles::new(prefix.clone()).current_dir_or_mount();
            let lib = gizlet_packages::apps::Library::new(prefix.clone());
            let lang = gizlet_base::settings::Settings::load(&gizlet_base::settings::settings_path(&profile_dir))
                .language
                .resolve_with_default(gizlet_base::settings::load_default_language(&prefix))
                .app_code();
            let index = gizlet_screenshots::store::list_for_library(&profile_dir, &lib, lang);
            Ok(json!({
                "items": index.items,
                "total_bytes": index.total_bytes,
            }))
        })
        .await;
        outcome(result)
    }

    async fn capture_screenshot(self: &Arc<Self>) -> Response<Body> {
        let prefix = self.prefix.clone();
        let result = blocking(move || {
            let profile_dir = gizlet_base::profiles::Profiles::new(prefix.clone()).current_dir_or_mount();
            let entry = gizlet_screenshots::capture_and_save(&profile_dir, None)
                .map_err(|msg| FsError::from_io(std::io::Error::other(msg), "screenshot"))?;
            Ok(json!({ "ok": true, "item": entry }))
        })
        .await;
        outcome(result)
    }

    async fn screenshots_zip(self: &Arc<Self>, query: &Query) -> Response<Body> {
        let filter = query.get("filter").to_string();
        let prefix = self.prefix.clone();
        let listed = blocking(move || {
            let profile_dir = gizlet_base::profiles::Profiles::new(prefix.clone()).current_dir_or_mount();
            let lib = gizlet_packages::apps::Library::new(prefix.clone());
            let lang = gizlet_base::settings::Settings::load(&gizlet_base::settings::settings_path(&profile_dir))
                .language
                .resolve_with_default(gizlet_base::settings::load_default_language(&prefix))
                .app_code();
            let index = gizlet_screenshots::store::list_for_library(&profile_dir, &lib, lang);
            let items: Vec<_> = index
                .items
                .into_iter()
                .filter(|item| match filter.as_str() {
                    "" | "all" => true,
                    "system" => item.source == gizlet_screenshots::ScreenshotSource::System,
                    app_id => item.app_id == app_id,
                })
                .collect();
            Ok((profile_dir, items))
        })
        .await;
        let (profile_dir, items) = match listed {
            Ok((dir, items)) if !items.is_empty() => (dir, items),
            Ok(_) => return fs_error(&FsError::Invalid("no screenshots to download".into())),
            Err(e) => return fs_error(&e),
        };
        let (tx, rx) = tokio::sync::mpsc::channel::<Bytes>(4);
        let awake = self.awake.clone();
        let busy = self.awake.hold();
        std::thread::spawn(move || {
            let mut report = |_: u64| awake.touch();
            let mut zip = ZipWriter::new(Channel::new(tx));
            let mut used = std::collections::HashSet::new();
            let mut result = Ok(());
            for item in &items {
                let Ok((mut file, size)) =
                    gizlet_screenshots::store::open_screenshot_for_read(&profile_dir, &item.path)
                else {
                    continue;
                };
                let zip_name = screenshot_zip_path(&item.id, &mut used);
                let modified = std::time::UNIX_EPOCH + Duration::from_secs(item.modified);
                result = zip.add_file(&zip_name, modified, size, &mut file, &mut report);
                if result.is_err() {
                    break;
                }
            }
            if result.is_ok() {
                let _ = zip.finish();
            }
            drop(busy);
        });
        let mut response = stream_response(StatusCode::OK, rx);
        let h = response.headers_mut();
        h.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/zip"));
        h.insert(header::CONTENT_DISPOSITION, disposition("attachment", "screenshots.zip"));
        response
    }

    /// This boot's journal: as server-sent events that follow it, or as text to download.
    fn logs(&self, query: &Query) -> Response<Body> {
        let unit = match query.get("unit") {
            "" | "*" => None,
            unit if logs::valid_unit(unit) => Some(unit.to_string()),
            unit => return fs_error(&FsError::Invalid(format!("{unit:?} is not a unit"))),
        };
        let download = query.get("download") == "1";
        let follow = !download && query.get("follow") == "1";
        let lines = query.get("lines").parse().unwrap_or(if download { logs::MAX_LINES } else { logs::DEFAULT_LINES });
        if unit.as_deref() == Some(logs::SESSION) {
            return session_log(lines, follow, download);
        }
        let mut child = match logs::journal(unit.as_deref(), lines, follow, !download) {
            Ok(child) => child,
            Err(e) => return json_response(StatusCode::SERVICE_UNAVAILABLE, json!({ "code": "unavailable", "message": format!("cannot run journalctl: {e}") })),
        };
        let Some(stdout) = child.stdout.take() else { return failure("journalctl has no output") };
        let child = Arc::new(Mutex::new(child));
        let (tx, rx) = tokio::sync::mpsc::channel::<Bytes>(64);
        {
            // Stops journalctl once the page goes away, and keeps a quiet stream open.
            let (tx, child) = (tx.clone(), child.clone());
            std::thread::spawn(move || {
                let mut quiet = Duration::ZERO;
                loop {
                    std::thread::sleep(Duration::from_secs(1));
                    quiet += Duration::from_secs(1);
                    if tx.is_closed() {
                        let _ = child.lock().unwrap().kill();
                        break;
                    }
                    if !matches!(child.lock().unwrap().try_wait(), Ok(None)) {
                        break;
                    }
                    if !download && quiet >= LOG_KEEPALIVE {
                        quiet = Duration::ZERO;
                        if tx.try_send(Bytes::from_static(b": still here\n\n")).is_err() && tx.is_closed() {
                            let _ = child.lock().unwrap().kill();
                            break;
                        }
                    }
                }
            });
        }
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                let block = if download {
                    Bytes::from(line + "\n")
                } else {
                    match logs::compact(&line) {
                        Some(entry) => Bytes::from(format!("data: {entry}\n\n")),
                        None => continue,
                    }
                };
                if tx.blocking_send(block).is_err() {
                    break;
                }
            }
            let mut child = child.lock().unwrap();
            let _ = child.kill();
            let _ = child.wait();
        });
        let mut response = stream_response(StatusCode::OK, rx);
        let h = response.headers_mut();
        if download {
            h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain; charset=utf-8"));
            h.insert(header::CONTENT_DISPOSITION, disposition("attachment", &format!("{}.txt", unit.as_deref().unwrap_or("journal"))));
        } else {
            h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
        }
        response
    }
}

/// The Launcher's and its apps' console, which boot-session copies to a file
/// rather than the journal: its last `lines` lines, then followed.
fn session_log(lines: u32, follow: bool, download: bool) -> Response<Body> {
    let path = logs::session_log();
    let Ok(file) = std::fs::File::open(&path) else {
        return json_response(StatusCode::SERVICE_UNAVAILABLE, json!({ "code": "unavailable", "message": format!("{} is not here: Gizlet OS copies the Launcher's console there", path.display()) }));
    };
    let (tx, rx) = tokio::sync::mpsc::channel::<Bytes>(64);
    std::thread::spawn(move || logs::follow_file(file, lines, follow, download, &tx));
    let mut response = stream_response(StatusCode::OK, rx);
    let h = response.headers_mut();
    if download {
        h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain; charset=utf-8"));
        h.insert(header::CONTENT_DISPOSITION, disposition("attachment", "gizlet-session.txt"));
    } else {
        h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
    }
    response
}

/// Whether `host` (a `Host` header) names the handheld as no other site can:
/// an IP address, `localhost`, or `hostname`, alone or with `.local`.
fn trusted_host(host: &str, hostname: &str) -> bool {
    let host = host.trim().to_ascii_lowercase();
    let port_ok = |port: &str| port.bytes().all(|b| b.is_ascii_digit());
    if let Some(rest) = host.strip_prefix('[') {
        return match rest.split_once(']') {
            Some((ip, "")) => ip.parse::<std::net::Ipv6Addr>().is_ok(),
            Some((ip, port)) => port.strip_prefix(':').is_some_and(port_ok) && ip.parse::<std::net::Ipv6Addr>().is_ok(),
            None => false,
        };
    }
    let name = match host.rsplit_once(':') {
        Some((name, port)) if port_ok(port) => name,
        Some(_) => return false,
        None => host.as_str(),
    };
    let name = name.trim_end_matches('.');
    if name.parse::<std::net::Ipv4Addr>().is_ok() || name == "localhost" {
        return true;
    }
    let own = hostname.trim().to_ascii_lowercase();
    !own.is_empty() && (name == own || name.strip_suffix(".local") == Some(own.as_str()))
}

/// Whether a request that changes something comes from the service's own
/// page, or from a tool that names no page.
fn same_origin(headers: &HeaderMap, scheme: &str) -> bool {
    let Some(origin) = headers.get(header::ORIGIN).and_then(|o| o.to_str().ok()) else { return true };
    let host = headers.get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("");
    origin.eq_ignore_ascii_case(&format!("{scheme}://{host}"))
}

/// A `Host` header without its port: `10.0.8.23`, `[2001:db8::23]`, `gizlet-a1b2.local`.
fn host_without_port(host: &str) -> &str {
    let host = host.trim();
    if host.starts_with('[') {
        return host.split_once(']').map_or(host, |(ip, _)| &host[..ip.len() + 1]);
    }
    host.rsplit_once(':').map_or(host, |(name, _)| name)
}

/// A query string: each value percent-encoded.
fn form(pairs: &[(&str, &str)]) -> String {
    let enc = |v: &str| -> String {
        v.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
    };
    pairs.iter().map(|(k, v)| format!("{}={}", enc(k), enc(v))).collect::<Vec<_>>().join("&")
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;")
}

/// Returns regular companion `.gzla` files declared by a Schema 4 or 5 `.gzl` manifest in the same folder.
fn companion_assets(file: &Path) -> Vec<PathBuf> {
    let Some(parent) = file.parent() else { return Vec::new() };
    let Ok(manifest) = gizlet_packages::apps::package_manifest(file) else { return Vec::new() };
    if manifest.schema() < 4 {
        return Vec::new();
    }
    manifest
        .assets
        .iter()
        .filter(|asset| asset.download)
        .map(|asset| parent.join(gizlet_packages::apps::asset_file(&manifest.id, &asset.name)))
        .filter(|path| std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_file()))
        .collect()
}

/// Removes `file` (and any companion `.gzla` files beside it) when `file` lives inside `uploads`
/// (either directly or in a per-upload job folder), then removes the empty job folder.
/// Resolves `path` under `uploads` without following a symlink at the leaf, allowing a
/// symlinked ancestor such as `/data -> /var/lib/gizlet` to match the canonical `uploads` root.
fn resolved_under_uploads(uploads: &Path, canon_uploads: &Path, path: &Path) -> Option<(PathBuf, usize)> {
    let check_inside = |resolved: PathBuf, base: &Path| -> Option<(PathBuf, usize)> {
        let inside = resolved.strip_prefix(base).ok()?;
        let mut depth = 0usize;
        for c in inside.components() {
            if !matches!(c, std::path::Component::Normal(_)) {
                return None;
            }
            depth += 1;
        }
        Some((resolved, depth))
    };
    if let Some(found) = check_inside(path.to_path_buf(), uploads) {
        return Some(found);
    }
    let name = path.file_name()?;
    let parent = std::fs::canonicalize(path.parent()?).ok()?;
    check_inside(parent.join(name), canon_uploads)
}

fn clean_used_upload(uploads: &Path, file: &Path, companions: &[PathBuf]) {
    let canon_uploads = std::fs::canonicalize(uploads).unwrap_or_else(|_| uploads.to_path_buf());
    let Some((resolved_file, depth)) = resolved_under_uploads(uploads, &canon_uploads, file) else {
        return;
    };
    if !matches!(depth, 1 | 2)
        || !std::fs::symlink_metadata(&resolved_file).is_ok_and(|meta| meta.file_type().is_file())
    {
        return;
    }
    let _ = std::fs::remove_file(&resolved_file);
    let parent = resolved_file.parent();
    for companion in companions {
        if let Some((resolved_comp, c_depth)) =
            resolved_under_uploads(uploads, &canon_uploads, companion)
        {
            if resolved_comp.parent() == parent
                && c_depth == depth
                && std::fs::symlink_metadata(&resolved_comp).is_ok_and(|meta| meta.file_type().is_file())
            {
                let _ = std::fs::remove_file(&resolved_comp);
            }
        }
    }
    if depth == 2 {
        if let Some(folder) = parent {
            let _ = std::fs::remove_dir(folder);
        }
    }
}

fn refused(why: Refused) -> Response<Body> {
    json_response(StatusCode::UNAUTHORIZED, json!({ "code": why.code(), "message": why.message() }))
}

fn redirect(status: StatusCode, to: &str) -> Response<Body> {
    let mut response = empty(status);
    if let Ok(value) = HeaderValue::from_str(to) {
        response.headers_mut().insert(header::LOCATION, value);
    }
    response
}

fn set_cookie(response: &mut Response<Body>, cookie: &str) {
    if let Ok(value) = HeaderValue::from_str(cookie) {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
}

/// Has systemd-resolved read the services it announces again.
fn reload_resolved() {
    let mut cmd = std::process::Command::new("systemctl");
    cmd.args(["try-reload-or-restart", "systemd-resolved.service"]).stderr(std::process::Stdio::null());
    let _ = gizlet_base::process::isolate_fds(&mut cmd).status();
}

/// Whether the filesystem holding `fd` is mounted read-only.
fn read_only(fd: i32) -> bool {
    let mut vfs: libc::statvfs = unsafe { std::mem::zeroed() };
    unsafe { libc::fstatvfs(fd, &mut vfs) == 0 && vfs.f_flag & libc::ST_RDONLY != 0 }
}

fn outcome(result: Result<serde_json::Value, FsError>) -> Response<Body> {
    match result {
        Ok(value) => json_response(StatusCode::OK, value),
        Err(e) => fs_error(&e),
    }
}

fn failed(result: Result<Result<serde_json::Value, String>, FsError>) -> Response<Body> {
    match result {
        Ok(Ok(value)) => json_response(StatusCode::OK, value),
        Ok(Err(message)) => failure(&message),
        Err(e) => fs_error(&e),
    }
}

/// A command or the installer refused: what it said.
fn failure(message: &str) -> Response<Body> {
    json_response(StatusCode::UNPROCESSABLE_ENTITY, json!({ "code": "failed", "message": message }))
}

/// Maps one screenshot's profile-relative `id` (`home/Screenshots/...` or `apps/...`) to a
/// unique ZIP archive entry path, avoiding basename collisions across apps and case-insensitive
/// archive extractors.
fn screenshot_zip_path(rel_id: &str, used_lower: &mut std::collections::HashSet<String>) -> String {
    let base = if let Some(rest) = rel_id.strip_prefix("home/Screenshots/") {
        if rest.starts_with("system/") {
            rest.to_string()
        } else {
            format!("system/{rest}")
        }
    } else {
        rel_id.trim_start_matches('/').to_string()
    };
    let clean = if base.is_empty() { "screenshot.png".to_string() } else { base };
    if used_lower.insert(clean.to_ascii_lowercase()) {
        return clean;
    }
    let (dir_prefix, file_name) = match clean.rsplit_once('/') {
        Some((d, f)) => (format!("{d}/"), f),
        None => (String::new(), clean.as_str()),
    };
    let (stem, ext) = match file_name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() && !e.is_empty() => (s, Some(e)),
        _ => (file_name, None),
    };
    for n in 1u32..10_000 {
        let candidate = match ext {
            Some(e) => format!("{dir_prefix}{stem}-{n}.{e}"),
            None => format!("{dir_prefix}{stem}-{n}"),
        };
        if used_lower.insert(candidate.to_ascii_lowercase()) {
            return candidate;
        }
    }
    clean
}

/// Adds `name` in `dir` to the archive as `zip_name`: a file, or a folder
/// with everything in it. The item chosen may be a link; links inside are left out.
fn add_tree<W: Write>(zip: &mut ZipWriter<W>, dir: i32, name: &str, zip_name: &str, report: &mut dyn FnMut(u64)) -> std::io::Result<()> {
    add_item(zip, dir, std::ffi::OsStr::new(name), zip_name, report, true)
}

/// Names inside go by what the filesystem has, so none is left out; one that
/// is not UTF-8 is written into the archive with U+FFFD where it is not.
fn add_item<W: Write>(zip: &mut ZipWriter<W>, dir: i32, name: &std::ffi::OsStr, zip_name: &str, report: &mut dyn FnMut(u64), top: bool) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    if name.as_bytes().ends_with(files::PART_SUFFIX.as_bytes()) {
        return Ok(());
    }
    let (stat, nofollow) = if top { (files::stat_follow(dir, name)?, 0) } else { (files::stat_at(dir, name)?, libc::O_NOFOLLOW) };
    if stat.dir {
        zip.add_dir(zip_name, stat.modified)?;
        let sub = files::open_at(dir, name, libc::O_DIRECTORY | nofollow)?;
        for (child, shown) in archive_names(files::names_raw(sub.as_raw_fd())?) {
            add_item(zip, sub.as_raw_fd(), &child, &format!("{zip_name}/{shown}"), report, false)?;
        }
    } else if stat.file {
        let fd = files::open_at(dir, name, nofollow | libc::O_NONBLOCK)?;
        let opened = files::fstat(fd.as_raw_fd())?;
        if !opened.file {
            return Ok(());
        }
        let mut file = std::fs::File::from(fd);
        if files::size_unknown(&file, &opened) {
            // A `/proc` or `/sys` file: as much as reading it gives.
            let data = files::read_whole(&mut file)?;
            zip.add_file(zip_name, opened.modified, data.len() as u64, &mut data.as_slice(), report)?;
        } else {
            zip.add_file(zip_name, opened.modified, opened.size, &mut file, report)?;
        }
    }
    Ok(())
}

/// The names a folder's items take in an archive, sorted: its own for each
/// UTF-8 name; for one that is not, U+FFFD for the bytes that are not, and
/// `~N` before the extension where that would take another item's name.
fn archive_names(mut children: Vec<std::ffi::OsString>) -> Vec<(std::ffi::OsString, String)> {
    children.sort();
    let mut taken: std::collections::HashSet<String> = children.iter().filter_map(|c| c.to_str().map(str::to_owned)).collect();
    children.into_iter().map(|child| {
        let shown = match child.to_str() {
            Some(name) => name.to_owned(),
            None => {
                let lossy = child.to_string_lossy().into_owned();
                let (stem, ext) = match lossy.rfind('.') {
                    Some(i) if i > 0 => (lossy[..i].to_owned(), lossy[i..].to_owned()),
                    _ => (lossy.clone(), String::new()),
                };
                let mut name = lossy;
                let mut n = 1;
                while taken.contains(&name) {
                    name = format!("{stem}~{n}{ext}");
                    n += 1;
                }
                taken.insert(name.clone());
                name
            }
        };
        (child, shown)
    }).collect()
}

/// A writer that sends what it writes to a response body in blocks.
struct Channel {
    tx: tokio::sync::mpsc::Sender<Bytes>,
    buf: Vec<u8>,
}

impl Channel {
    fn new(tx: tokio::sync::mpsc::Sender<Bytes>) -> Channel {
        Channel { tx, buf: Vec::with_capacity(READ_BLOCK) }
    }

    fn send(&mut self) -> std::io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let block = Bytes::from(std::mem::replace(&mut self.buf, Vec::with_capacity(READ_BLOCK)));
        self.tx.blocking_send(block).map_err(|_| std::io::Error::from(std::io::ErrorKind::BrokenPipe))
    }
}

impl Write for Channel {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.buf.extend_from_slice(data);
        if self.buf.len() >= READ_BLOCK {
            self.send()?;
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.send()
    }
}

/// Runs file work off the server's thread.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T, FsError> + Send + 'static) -> Result<T, FsError> {
    tokio::task::spawn_blocking(work).await.unwrap_or_else(|e| Err(FsError::Io(e.to_string())))
}

/// A query string's values, percent-decoded.
struct Query(Vec<(String, String)>);

impl Query {
    fn parse(query: &str) -> Query {
        Query(query.split('&').filter(|p| !p.is_empty()).map(|pair| {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            (decode(k), decode(v))
        }).collect())
    }

    fn get(&self, key: &str) -> &str {
        self.0.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str()).unwrap_or("")
    }

    fn all<'a>(&'a self, key: &'a str) -> impl Iterator<Item = &'a str> {
        self.0.iter().filter(move |(k, _)| k == key).map(|(_, v)| v.as_str())
    }
}

fn decode(text: &str) -> String {
    fn digit(b: u8) -> Option<u8> {
        (b as char).to_digit(16).map(|d| d as u8)
    }
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 3 <= bytes.len() {
            if let (Some(high), Some(low)) = (digit(bytes[i + 1]), digit(bytes[i + 2])) {
                out.push(high << 4 | low);
                i += 3;
                continue;
            }
        }
        out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `bytes=A-B`, `bytes=A-` or `bytes=-N` as a half-open range, or None when
/// none of it is in the file. Other forms are served whole.
fn parse_range(range: &str, size: u64) -> Option<(u64, u64)> {
    let spec = range.trim().strip_prefix("bytes=")?;
    if spec.contains(',') {
        return Some((0, size));
    }
    let (a, b) = spec.split_once('-')?;
    let (a, b) = (a.trim(), b.trim());
    if a.is_empty() {
        let n: u64 = b.parse().ok()?;
        if n == 0 || size == 0 {
            return None;
        }
        return Some((size.saturating_sub(n), size));
    }
    let start: u64 = a.parse().ok()?;
    if start >= size {
        return None;
    }
    let end = if b.is_empty() { size } else { b.parse::<u64>().ok()?.saturating_add(1).min(size) };
    (end > start).then_some((start, end))
}

/// `bytes START-END/TOTAL`.
fn parse_content_range(value: &str) -> Option<(u64, u64, u64)> {
    let spec = value.trim().strip_prefix("bytes ")?;
    let (range, total) = spec.split_once('/')?;
    let (start, end) = range.split_once('-')?;
    Some((start.trim().parse().ok()?, end.trim().parse().ok()?, total.trim().parse().ok()?))
}

/// Reads a body of exactly `length` bytes, giving up when it pauses too long;
/// `progress` hears how much has arrived.
async fn read_body(mut body: Incoming, length: u64, progress: impl Fn(u64)) -> Option<Bytes> {
    let mut data = bytes::BytesMut::with_capacity(length as usize);
    loop {
        let frame = tokio::time::timeout(BODY_IDLE, body.frame()).await.ok()?;
        match frame {
            None => break,
            Some(Ok(frame)) => {
                if let Ok(chunk) = frame.into_data() {
                    if data.len() as u64 + chunk.len() as u64 > length {
                        return None;
                    }
                    data.extend_from_slice(&chunk);
                    progress(data.len() as u64);
                }
            }
            Some(Err(_)) => return None,
        }
    }
    (data.len() as u64 == length).then(|| data.freeze())
}

async fn read_json<T: for<'de> Deserialize<'de>>(request: Request<Incoming>, limit: usize) -> Result<T, Response<Body>> {
    let body = tokio::time::timeout(JSON_BODY, Limited::new(request.into_body(), limit).collect()).await
        .map_err(|_| closing(fs_error(&FsError::Invalid("the request's body did not arrive in time".into()))))?
        .map_err(|_| closing(fs_error(&FsError::Invalid("the request is too large or did not arrive".into()))))?;
    serde_json::from_slice(&body.to_bytes()).map_err(|e| fs_error(&FsError::Invalid(format!("cannot read the request: {e}"))))
}

fn full(bytes: impl Into<Bytes>) -> Body {
    Full::new(bytes.into()).map_err(|never| match never {}).boxed_unsync()
}

fn empty(status: StatusCode) -> Response<Body> {
    let mut response = Response::new(full(Bytes::new()));
    *response.status_mut() = status;
    response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn page(body: &'static str, kind: &'static str) -> Response<Body> {
    page_owned(body.to_string(), kind)
}

fn page_owned(body: String, kind: &'static str) -> Response<Body> {
    let mut response = Response::new(full(body));
    let h = response.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(kind));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    // `no-referrer` causes browsers to send `Origin: null` on same-origin form
    // POSTs, which `same_origin()` rejects; `same-origin` still omits Referer cross-origin.
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static("same-origin"));
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'self'; img-src 'self' data: blob:; media-src 'self' blob:; style-src 'self' 'unsafe-inline'; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'"),
    );
    response
}

/// A refusal sent once the request's body (up to 1 MiB) has arrived, then
/// the connection closed: answered before the body was read, the client
/// could see the connection reset instead of why, as an upload with a
/// session that ended would.
async fn after_body(request: Request<Incoming>, response: Response<Body>) -> Response<Body> {
    let _ = tokio::time::timeout(JSON_BODY, Limited::new(request.into_body(), 1 << 20).collect()).await;
    closing(response)
}

/// The response, and the connection closed after it: its request was not read whole.
fn closing(mut response: Response<Body>) -> Response<Body> {
    response.headers_mut().insert(header::CONNECTION, HeaderValue::from_static("close"));
    response
}

fn json_response(status: StatusCode, value: serde_json::Value) -> Response<Body> {
    let mut response = Response::new(full(value.to_string()));
    *response.status_mut() = status;
    let h = response.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn error(status: StatusCode, e: &FsError) -> Response<Body> {
    json_response(status, json!({ "code": e.code(), "message": e.message() }))
}

fn fs_error(e: &FsError) -> Response<Body> {
    let status = match e {
        FsError::Forbidden(_) => StatusCode::FORBIDDEN,
        FsError::NotFound(_) => StatusCode::NOT_FOUND,
        FsError::Exists(_) => StatusCode::CONFLICT,
        FsError::Space(_) => StatusCode::INSUFFICIENT_STORAGE,
        FsError::TooLarge(_) => StatusCode::PAYLOAD_TOO_LARGE,
        FsError::Name(_) | FsError::Invalid(_) => StatusCode::BAD_REQUEST,
        FsError::Io(_) => StatusCode::INTERNAL_SERVER_ERROR,
    };
    error(status, e)
}

/// `body`, cut short once its session ends: a log followed, a file or a zip
/// on its way stops, and what feeds it sees the channel close.
fn until_ended(body: Body, ended: tokio::sync::watch::Receiver<bool>) -> Body {
    let frames = futures_util::stream::unfold(Some((body, ended)), |state| async move {
        let (mut body, mut ended) = state?;
        if *ended.borrow() {
            return None;
        }
        tokio::select! {
            frame = body.frame() => frame.map(|frame| (frame, Some((body, ended)))),
            // Ended, or gone with the session.
            _ = ended.changed() => None,
        }
    });
    BodyExt::boxed_unsync(StreamBody::new(frames))
}

fn stream_response(status: StatusCode, mut rx: tokio::sync::mpsc::Receiver<Bytes>) -> Response<Body> {
    let stream = futures_util::stream::poll_fn(move |cx| rx.poll_recv(cx).map(|block| block.map(|b| Ok::<_, Error>(Frame::data(b)))));
    let mut response = Response::new(BodyExt::boxed_unsync(StreamBody::new(stream)));
    *response.status_mut() = status;
    response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response.headers_mut().insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    response
}

/// `Content-Disposition` with an ASCII fallback and the UTF-8 name.
fn disposition(kind: &str, name: &str) -> HeaderValue {
    let ascii: String = name.chars().map(|c| if c.is_ascii_graphic() && c != '"' && c != '\\' || c == ' ' { c } else { '_' }).collect();
    let encoded: String = name.bytes().map(|b| {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }
    }).collect();
    HeaderValue::from_str(&format!("{kind}; filename=\"{ascii}\"; filename*=UTF-8''{encoded}")).unwrap_or_else(|_| HeaderValue::from_static("attachment"))
}

/// What a browser may show in place; never HTML or SVG, which could run script.
fn media_type(name: &str) -> &'static str {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "mkv" => "video/x-matroska",
        "mp3" => "audio/mpeg",
        "m4a" | "aac" => "audio/mp4",
        "flac" => "audio/flac",
        "ogg" | "oga" => "audio/ogg",
        "opus" => "audio/opus",
        "wav" => "audio/wav",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "pdf" => "application/pdf",
        "txt" | "log" | "ini" | "cfg" | "md" | "json" | "csv" | "srt" | "toml" | "yaml" | "yml" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_follow_rfc_9110() {
        assert_eq!(parse_range("bytes=0-99", 1000), Some((0, 100)));
        assert_eq!(parse_range("bytes=900-", 1000), Some((900, 1000)));
        assert_eq!(parse_range("bytes=-100", 1000), Some((900, 1000)));
        assert_eq!(parse_range("bytes=990-2000", 1000), Some((990, 1000)));
        assert_eq!(parse_range("bytes=1000-", 1000), None);
        assert_eq!(parse_range("bytes=0-0,5-6", 1000), Some((0, 1000)));
        assert_eq!(parse_content_range("bytes 8388608-16777215/16777216"), Some((8_388_608, 16_777_215, 16_777_216)));
        assert_eq!(parse_content_range("bytes */100"), None);
    }

    #[test]
    fn queries_and_headers_decode() {
        let q = Query::parse("path=%2Fmedia%2Ftf2%2F%E5%B0%8F.gba&p=a&p=b+c");
        assert_eq!(q.get("path"), "/media/tf2/小.gba");
        assert_eq!(q.all("p").collect::<Vec<_>>(), ["a", "b c"]);
        assert_eq!(q.get("missing"), "");
        assert_eq!(decode("100%"), "100%");
        assert_eq!(decode("%zz"), "%zz");
        assert_eq!(disposition("attachment", "小王子.zip").to_str().unwrap(), "attachment; filename=\"___.zip\"; filename*=UTF-8''%E5%B0%8F%E7%8E%8B%E5%AD%90.zip");
        assert_eq!(media_type("page.html"), "application/octet-stream");
        assert_eq!(media_type("icon.SVG"), "application/octet-stream");
        assert_eq!(media_type("trip.MP4"), "video/mp4");
    }

    #[test]
    fn names_that_are_not_utf8_never_take_another_item_s_name_in_an_archive() {
        use std::os::unix::ffi::OsStrExt;
        let raw = |b: &[u8]| std::ffi::OsStr::from_bytes(b).to_os_string();
        let names = archive_names(vec![raw(b"save-\xff.srm"), raw("save-\u{fffd}.srm".as_bytes()), raw(b"save-\xfe.srm"), raw(b"a.txt"), raw(b"\xff")]);
        let shown: Vec<&str> = names.iter().map(|(_, s)| s.as_str()).collect();
        assert_eq!(shown, ["a.txt", "save-\u{fffd}.srm", "save-\u{fffd}~1.srm", "save-\u{fffd}~2.srm", "\u{fffd}"]);
        assert_eq!(names[2].0, raw(b"save-\xfe.srm"), "each name stays with its own file");
    }

    #[test]
    fn only_names_no_other_site_can_have_reach_the_handheld() {
        for host in ["192.168.1.23", "192.168.1.23:8080", "[2001:db8::23]", "[fe80::1]:80", "localhost:8851", "gizlet-a1b2.local", "Gizlet-A1B2.LOCAL:80", "gizlet-a1b2", "gizlet-a1b2.local."] {
            assert!(trusted_host(host, "gizlet-a1b2"), "{host}");
        }
        for host in ["", "evil.example", "evil.example:80", "gizlet-a1b2.evil.example", "other.local", "2001:db8::23", "[2001:db8::23]x", "192.168.1.23:http", "local"] {
            assert!(!trusted_host(host, "gizlet-a1b2"), "{host}");
        }
        assert!(!trusted_host(".local", ""), "a handheld with no name");
    }

    #[test]
    fn only_the_page_itself_or_a_tool_may_change_things() {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("192.168.1.23"));
        assert!(same_origin(&headers, "http"), "curl names no page");
        headers.insert(header::ORIGIN, HeaderValue::from_static("http://192.168.1.23"));
        assert!(same_origin(&headers, "http"));
        assert!(!same_origin(&headers, "https"));
        headers.insert(header::ORIGIN, HeaderValue::from_static("https://example.com"));
        assert!(!same_origin(&headers, "http"));
        headers.insert(header::ORIGIN, HeaderValue::from_static("null"));
        assert!(!same_origin(&headers, "http"));
        assert_eq!(host_without_port("10.0.8.23:443"), "10.0.8.23");
        assert_eq!(host_without_port("[2001:db8::23]:443"), "[2001:db8::23]");
        assert_eq!(host_without_port("gizlet-a1b2.local"), "gizlet-a1b2.local");
        assert_eq!(form(&[("r", "http://10.0.8.23"), ("n", "a_b-c")]), "r=http%3A%2F%2F10.0.8.23&n=a_b-c");
        assert_eq!(escape("<a href=\"x\">&'"), "&lt;a href=&quot;x&quot;&gt;&amp;&#39;");
    }

    #[test]
    fn clean_used_upload_removes_staged_companions_and_keeps_user_files() {
        let root = std::env::temp_dir().join(format!("gizlet-remote-clean-companions-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let uploads = root.join("device/remote-uploads");
        let job = uploads.join("job123");
        let home = root.join("home");
        std::fs::create_dir_all(&job).unwrap();
        std::fs::create_dir_all(&home).unwrap();

        // Job-folder upload: removes .gzl, companion .gzla, and the now-empty job folder.
        let job_gzl = job.join("app.gzl");
        let job_gzla = job.join("dev.example.app-assets-common.gzla");
        std::fs::write(&job_gzl, b"gzl").unwrap();
        std::fs::write(&job_gzla, b"gzla").unwrap();
        clean_used_upload(&uploads, &job_gzl, std::slice::from_ref(&job_gzla));
        assert!(!job_gzl.exists() && !job_gzla.exists() && !job.exists());

        // Flat upload in uploads/: removes .gzl and its companion, leaves unrelated uploads intact.
        let flat_gzl = uploads.join("app.gzl");
        let flat_gzla = uploads.join("dev.example.app-assets-common.gzla");
        let unrelated = uploads.join("other.gzla");
        std::fs::write(&flat_gzl, b"gzl").unwrap();
        std::fs::write(&flat_gzla, b"gzla").unwrap();
        std::fs::write(&unrelated, b"keep").unwrap();
        clean_used_upload(&uploads, &flat_gzl, std::slice::from_ref(&flat_gzla));
        assert!(!flat_gzl.exists() && !flat_gzla.exists());
        assert!(unrelated.exists());

        // Ordinary user folder: preserves both .gzl and companion .gzla.
        let user_gzl = home.join("app.gzl");
        let user_gzla = home.join("dev.example.app-assets-common.gzla");
        std::fs::write(&user_gzl, b"gzl").unwrap();
        std::fs::write(&user_gzla, b"gzla").unwrap();
        clean_used_upload(&uploads, &user_gzl, std::slice::from_ref(&user_gzla));
        assert!(user_gzl.exists() && user_gzla.exists());

        // Symlinked ancestor (e.g. `/data -> /var/lib/gizlet`): removes uploaded file + companion,
        // while a leaf symlink inside uploads pointing outside is left untouched (target intact).
        let alias = root.join("data-alias");
        std::os::unix::fs::symlink(root.join("device"), &alias).unwrap();
        let aliased_gzl = alias.join("remote-uploads/aliased.gzl");
        let aliased_gzla = alias.join("remote-uploads/dev.example.app-assets-c.gzla");
        std::fs::write(&aliased_gzl, b"gzl").unwrap();
        std::fs::write(&aliased_gzla, b"gzla").unwrap();
        clean_used_upload(&uploads, &aliased_gzl, std::slice::from_ref(&aliased_gzla));
        assert!(!uploads.join("aliased.gzl").exists() && !uploads.join("dev.example.app-assets-c.gzla").exists());

        let leaf_link = uploads.join("escape.gzl");
        std::os::unix::fs::symlink(&user_gzl, &leaf_link).unwrap();
        clean_used_upload(&uploads, &leaf_link, &[]);
        assert!(user_gzl.exists(), "target outside uploads must stay");
        assert!(std::fs::symlink_metadata(&leaf_link).is_ok(), "leaf symlink is not followed or removed");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn report_state_retries_failed_reports_and_reacts_to_address_and_host_changes() {
        let mut state = ReportState::default();
        let t0 = BootInstant::now();
        let snap = |host: &str, addrs: &[&str]| LanSnapshot {
            host: host.to_string(),
            addresses: addrs.iter().map(|s| (*s).to_string()).collect(),
        };
        let empty = snap("gizlet", &[]);
        let usb = snap("gizlet", &["169.254.10.137"]);
        let usb_named = snap("gizlet-a101", &["169.254.10.137"]);
        let ip1 = snap("gizlet-a101", &["192.168.1.33"]);
        let ip2 = snap("gizlet-a101", &["192.168.4.131"]);

        // First boot before Wi-Fi/USB: initial attempt with no addresses fails -> no offline spin.
        assert!(state.should_report(t0, &empty));
        state.finish(t0, empty.clone(), None);
        assert!(!state.should_report(t0 + REPORT_RETRY * 4, &empty));

        // USB AutoIP comes up: address change triggers immediately and retries until usb-relay connects.
        let t1 = t0 + Duration::from_secs(2);
        assert!(state.should_report(t1, &usb));
        state.finish(t1, usb.clone(), None);
        assert!(!state.should_report(t1 + REPORT_RETRY - Duration::from_secs(1), &usb));
        assert!(state.should_report(t1 + REPORT_RETRY, &usb));
        let t1_ok = t1 + REPORT_RETRY;
        state.finish(t1_ok, usb.clone(), Some(usb.clone()));
        assert!(!state.should_report(t1_ok + Duration::from_secs(3600), &usb));

        // Hostname changes (gizlet-hostname.service) with the same USB IP -> triggers immediately.
        assert!(state.should_report(t1_ok + Duration::from_secs(1), &usb_named));
        state.finish(t1_ok + Duration::from_secs(2), usb_named.clone(), Some(usb_named.clone()));
        assert!(!state.should_report(t1_ok + Duration::from_secs(3600), &usb_named));

        // Switching networks before REPORT_RETRY elapsed triggers immediately.
        let t2 = t1_ok + Duration::from_secs(30);
        assert!(state.should_report(t2, &ip1));
        state.finish(t2, ip1.clone(), None);
        assert!(!state.should_report(t2 + REPORT_RETRY - Duration::from_secs(1), &ip1));
        assert!(state.should_report(t2 + REPORT_RETRY, &ip1));
        assert!(state.should_report(t2 + Duration::from_secs(1), &ip2));

        // Stale report finishes with ip1 after device already moved to ip2 -> immediately re-reports ip2.
        let t3 = t2 + Duration::from_secs(5);
        state.finish(t3, ip1.clone(), Some(ip1.clone()));
        assert!(state.should_report(t3, &ip2));

        // Confirmed ip2 stops further reports until host or addresses change again.
        let t4 = t3 + Duration::from_secs(1);
        state.finish(t4, ip2.clone(), Some(ip2.clone()));
        assert!(!state.should_report(t4 + Duration::from_secs(3600), &ip2));
        assert!(state.should_report(t4 + Duration::from_secs(1), &ip1));
        assert!(state.should_report(t4 + Duration::from_secs(1), &empty));
    }

    #[test]
    fn web_ui_covers_all_place_and_storage_ids_with_guide_mount() {
        assert!(INDEX.contains(r#"id="guide""#), "index.html exposes the directory guide container");
        // Every place id emitted by Server::places() and storage id emitted by system::info()
        // must have localized labels (zh + en) and metadata entries in web/app.js.
        let (zh, en) = SCRIPT.split_once("\n  en: {").expect("app.js defines zh and en string tables");
        for id in ["home", "screenshots", "tf1", "tf2", "profile", "device", "root"] {
            let key = format!("{id}: '");
            assert!(zh.contains(&key), "STR.zh missing place label {key}");
            assert!(en.contains(&key), "STR.en missing place label {key}");
            assert!(SCRIPT.contains(&format!("{id}: {{icon:")), "PLACE_META missing {id}");
        }
        for key in ["tf1Note: '", "tf2Note: '", "profileNote: '", "sData: '", "sTf1: '", "sTf2: '", "gTf1Root: '", "gTf2Root: '", "gRomsDir: '", "gTf1Apps: '", "gTf1Shared: '"] {
            assert!(zh.contains(key), "STR.zh missing {key}");
            assert!(en.contains(key), "STR.en missing {key}");
        }
        for guide_key in ["'tf1:'", "'tf2:'", "'tf1:roms'", "'tf2:roms'", "'tf1:apps'", "'tf1:shared'"] {
            assert!(SCRIPT.contains(guide_key), "DIR_GUIDES missing {guide_key}");
        }
    }

    #[test]
    fn screenshot_zip_paths_stay_unique_across_apps_and_case_collisions() {
        let mut used = std::collections::HashSet::new();
        let a = screenshot_zip_path("apps/io.ppsspp/PSP/SCREENSHOT/ULUS1/0001.png", &mut used);
        let b = screenshot_zip_path("apps/io.ppsspp/PSP/SCREENSHOT/ULUS2/0001.png", &mut used);
        let c = screenshot_zip_path("apps/io.other/screenshots/0001.png", &mut used);
        let d = screenshot_zip_path("home/Screenshots/system/0001.png", &mut used);
        let e = screenshot_zip_path("home/Screenshots/io.other/0001.png", &mut used);
        let f = screenshot_zip_path("apps/io.other/screenshots/0001.PNG", &mut used);
        assert_eq!(a, "apps/io.ppsspp/PSP/SCREENSHOT/ULUS1/0001.png");
        assert_eq!(b, "apps/io.ppsspp/PSP/SCREENSHOT/ULUS2/0001.png");
        assert_eq!(c, "apps/io.other/screenshots/0001.png");
        assert_eq!(d, "system/0001.png");
        assert_eq!(e, "system/io.other/0001.png");
        assert_eq!(f, "apps/io.other/screenshots/0001-1.PNG");
    }
}
