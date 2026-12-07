//! The service's HTTP server: hyper on one tokio thread, with file work on
//! blocking threads.
//!
//! - Connections are taken only on the handheld's Wi-Fi and Ethernet
//!   addresses; others, such as a cellular modem's, are closed at once.
//! - `Host` must be one of the service's addresses or `NAME.local`, else 421,
//!   so a page elsewhere cannot reach it through DNS rebinding; requests that
//!   change anything must come from the service's own page (`Origin`).
//! - Every `/api/` request but pairing needs the `gizlet_files` cookie, which
//!   pairing with the QR code's key or the access code sets. Sessions live in
//!   memory only.

use super::fs::{self, FsError, Place, PlaceId};
use super::upload::{Uploads, WriteError, CHUNK};
use super::zip::ZipWriter;
use super::{
    access_code, agent_label, base64url, hex, random, read_lines, Client, Direction, FromServer, Hello, InstallPhase, InstallRequest, Ready, Received,
    ToServer, Transfer,
};
use crate::network::{self, Kind};
use bytes::Bytes;
use http_body_util::{combinators::UnsyncBoxBody, BodyExt, Full, Limited, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::header::{self, HeaderMap, HeaderValue};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use serde::Deserialize;
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::io::Write;
use std::net::IpAddr;
use std::os::fd::AsRawFd;
use std::os::unix::fs::FileExt;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;

type Error = Box<dyn std::error::Error + Send + Sync>;
type Body = UnsyncBoxBody<Bytes, Error>;

const INDEX: &str = include_str!("web/index.html");
const SCRIPT: &str = include_str!("web/app.js");
const STYLE: &str = include_str!("web/style.css");

const COOKIE: &str = "gizlet_files";
/// Wrong access codes in a row before the code and key change.
const PAIR_TRIES: u32 = 5;
/// How long codes are refused after the code changed for wrong tries: 30
/// seconds, doubling each time up to ten minutes, until a code pairs or X is
/// pressed on the handheld. A wrong key does not count: it cannot be guessed.
fn lockout(times: u32) -> Duration {
    Duration::from_secs((30u64 << times.saturating_sub(1).min(5)).min(600))
}
/// A browser with no request for this long no longer counts as connected.
const CONNECTED_FOR: Duration = Duration::from_secs(60);
/// How often the service tells the Launcher the page is in use.
const ACTIVITY_EVERY: Duration = Duration::from_secs(15);
/// How often a transfer's progress is told, at most.
const PROGRESS_EVERY: Duration = Duration::from_millis(250);
const MAX_SESSIONS: usize = 16;
const MAX_CONNECTIONS: usize = 64;
const MAX_INSTALLS: usize = 32;
/// How long a chunk's body may pause before the request is dropped.
const BODY_IDLE: Duration = Duration::from_secs(30);
const READ_BLOCK: usize = 256 * 1024;

/// Serves until standard input closes or SIGTERM, then deletes unfinished uploads.
pub fn serve(hello: Hello) -> Result<(), String> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| format!("cannot start: {e}"))?;
    runtime.block_on(async move {
        let (listener, port) = bind().await?;
        let server = Arc::new(Server::new(hello, port));
        server.refresh_addresses(true);
        let (lines, mut messages) = tokio::sync::mpsc::unbounded_channel::<ToServer>();
        std::thread::spawn(move || {
            read_lines(std::io::stdin().lock(), |message| {
                let _ = lines.send(message);
            });
        });
        let connections = Arc::new(Semaphore::new(MAX_CONNECTIONS));
        let mut tick = tokio::time::interval(Duration::from_secs(2));
        let stop = stopped();
        tokio::pin!(stop);
        loop {
            tokio::select! {
                accepted = listener.accept() => {
                    let Ok((stream, _)) = accepted else {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    };
                    let local = stream.local_addr().map(|a| a.ip()).ok();
                    let Some(permit) = local.filter(|ip| server.accepts(*ip)).and_then(|_| connections.clone().try_acquire_owned().ok()) else {
                        drop(stream);
                        continue;
                    };
                    let server = server.clone();
                    tokio::spawn(async move {
                        let service = service_fn(move |request| {
                            let server = server.clone();
                            async move { Ok::<_, Infallible>(server.handle(request).await) }
                        });
                        let _ = http1::Builder::new()
                            .timer(TokioTimer::new())
                            .header_read_timeout(Duration::from_secs(30))
                            .serve_connection(TokioIo::new(stream), service)
                            .await;
                        drop(permit);
                    });
                }
                message = messages.recv() => match message {
                    Some(message) => server.on_message(message),
                    None => break,
                },
                _ = tick.tick() => {
                    server.refresh_addresses(false);
                    server.report_clients();
                }
                () = &mut stop => break,
            }
        }
        server.uploads.cancel_all();
        Ok(())
    })
}

/// Port 80 where it can, so the address has no port; else 8080, else any.
/// `GIZLET_FILES_PORT` chooses one (0 for any free port), as tests do.
async fn bind() -> Result<(TcpListener, u16), String> {
    let chosen: Option<u16> = std::env::var("GIZLET_FILES_PORT").ok().and_then(|p| p.parse().ok());
    let ports: &[u16] = if cfg!(feature = "gizlet-os") { &[80, 8080, 0] } else { &[8080, 8081, 0] };
    let ports = chosen.as_ref().map(std::slice::from_ref).unwrap_or(ports);
    let mut last = None;
    for &port in ports {
        // Both families on one socket where the system has IPv6 (Linux and macOS
        // accept IPv4 on it as mapped addresses), IPv4 alone where it has not.
        for any in ["::", "0.0.0.0"] {
            match TcpListener::bind((any, port)).await {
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
    #[cfg(unix)]
    if let Ok(mut term) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
        term.recv().await;
        return;
    }
    std::future::pending::<()>().await
}

/// On a computer, `GIZLET_FILES_CODE` fixes the first access code, for
/// development and screenshots. Gizlet OS always makes one up.
fn fixed_code() -> Option<String> {
    if cfg!(feature = "gizlet-os") {
        return None;
    }
    std::env::var("GIZLET_FILES_CODE").ok().filter(|c| c.len() == 6 && c.bytes().all(|b| b.is_ascii_digit()))
}

/// The addresses served: those of the Wi-Fi and Ethernet connections. On a
/// computer with simulated devices (`GIZLET_FAKE_DEVICES=1`), the simulated
/// Wi-Fi's, as the Launcher shows it, so screenshots show no real network.
fn addresses() -> Vec<IpAddr> {
    if !cfg!(feature = "gizlet-os") && std::env::var_os("GIZLET_FAKE_DEVICES").is_some_and(|v| v == "1") {
        return vec![IpAddr::from([192, 168, 31, 42])];
    }
    network::links().into_iter().filter(|link| served(link.kind)).flat_map(|link| link.addresses).collect()
}

/// Whether connections on an interface of this kind are served.
fn served(kind: Kind) -> bool {
    match kind {
        Kind::Wifi | Kind::Ethernet => true,
        // A computer names no kinds: its own network is fine for development.
        Kind::Other => !cfg!(feature = "gizlet-os"),
        Kind::Cellular => false,
    }
}

struct ClientState {
    agent: String,
    last: Instant,
    queued: (u64, u64),
}

struct Install {
    state: InstallPhase,
    message: Option<String>,
    client: u64,
}

struct State {
    code: String,
    key: String,
    failures: u32,
    /// How many times wrong codes changed the code since one last paired, and until when codes are refused.
    lockouts: u32,
    locked_until: Option<Instant>,
    /// Session cookie → client.
    sessions: HashMap<String, u64>,
    clients: HashMap<u64, ClientState>,
    next_client: u64,
    ips: HashSet<IpAddr>,
    hosts: HashSet<String>,
    ready: Option<Ready>,
    reported: Vec<Client>,
    installs: HashMap<String, Install>,
    next_install: u64,
    activity: Option<Instant>,
    progress: HashMap<String, Instant>,
}

pub struct Server {
    hello: Hello,
    places: Vec<Place>,
    port: u16,
    state: Mutex<State>,
    uploads: Uploads,
    out: Mutex<std::io::Stdout>,
}

impl Server {
    fn new(hello: Hello, port: u16) -> Server {
        let mut places = vec![Place::new(PlaceId::Home, hello.home.clone())];
        if let Some(tf2) = &hello.tf2 {
            places.push(Place::new(PlaceId::Tf2, tf2.clone()));
        }
        Server {
            places,
            port,
            state: Mutex::new(State {
                code: fixed_code().unwrap_or_else(access_code),
                key: base64url(&random(32)),
                failures: 0,
                lockouts: 0,
                locked_until: None,
                sessions: HashMap::new(),
                clients: HashMap::new(),
                next_client: 1,
                ips: HashSet::new(),
                hosts: HashSet::new(),
                ready: None,
                reported: Vec::new(),
                installs: HashMap::new(),
                next_install: 1,
                activity: None,
                progress: HashMap::new(),
            }),
            uploads: Uploads::default(),
            out: Mutex::new(std::io::stdout()),
            hello,
        }
    }

    fn emit(&self, message: &FromServer) {
        let Ok(line) = serde_json::to_string(message) else { return };
        let mut out = self.out.lock().unwrap();
        // A Launcher that is gone closes standard input too, which ends the service.
        let _ = writeln!(out, "{line}").and_then(|()| out.flush());
    }

    fn with_port(&self, host: &str) -> String {
        if self.port == 80 { host.to_string() } else { format!("{host}:{}", self.port) }
    }

    /// Looks at the addresses again; tells the Launcher when they changed, or when `force`.
    fn refresh_addresses(&self, force: bool) {
        let mut ips = addresses();
        ips.sort();
        ips.dedup();
        let mut state = self.state.lock().unwrap();
        let set: HashSet<IpAddr> = ips.iter().copied().collect();
        if !force && set == state.ips {
            return;
        }
        let mut hosts = HashSet::new();
        let (mut v4, mut v6) = (Vec::new(), Vec::new());
        for ip in &ips {
            let host = match ip {
                IpAddr::V4(v4) => v4.to_string(),
                IpAddr::V6(v6) => format!("[{v6}]"),
            };
            let url = format!("http://{}", self.with_port(&host));
            if ip.is_ipv4() { v4.push(url) } else { v6.push(url) }
            hosts.insert(self.with_port(&host));
            hosts.insert(format!("{host}:{}", self.port));
        }
        // IPv4 is what people type; an IPv6-only network gets its IPv6 addresses.
        let urls = if v4.is_empty() { v6 } else { v4 };
        let name = self.hello.device.to_ascii_lowercase();
        let local = (!name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')).then(|| {
            hosts.insert(self.with_port(&format!("{name}.local")));
            hosts.insert(format!("{name}.local:{}", self.port));
            format!("http://{}", self.with_port(&format!("{name}.local")))
        });
        if !cfg!(feature = "gizlet-os") {
            for host in ["localhost", "127.0.0.1"] {
                hosts.insert(self.with_port(host));
                hosts.insert(format!("{host}:{}", self.port));
            }
        }
        state.ips = set;
        state.hosts = hosts;
        let ready = Ready { urls, local, code: state.code.clone(), key: state.key.clone() };
        state.ready = Some(ready.clone());
        drop(state);
        self.emit(&FromServer::Ready(ready));
    }

    fn accepts(&self, ip: IpAddr) -> bool {
        // An IPv4 connection to the dual-stack socket arrives as ::ffff:a.b.c.d.
        let ip = ip.to_canonical();
        (!cfg!(feature = "gizlet-os") && ip.is_loopback()) || self.state.lock().unwrap().ips.contains(&ip)
    }

    /// New code and key; tells the Launcher.
    fn rekey(state: &mut State) -> Ready {
        state.code = access_code();
        state.key = base64url(&random(32));
        state.failures = 0;
        let ready = Ready { code: state.code.clone(), key: state.key.clone(), ..state.ready.clone().unwrap_or(Ready { urls: Vec::new(), local: None, code: String::new(), key: String::new() }) };
        state.ready = Some(ready.clone());
        ready
    }

    fn on_message(&self, message: ToServer) {
        match message {
            ToServer::Hello(_) => {}
            ToServer::Reset(_) => {
                let ready = {
                    let mut state = self.state.lock().unwrap();
                    state.sessions.clear();
                    state.clients.clear();
                    // Someone at the handheld chose a new code: it may be entered at once.
                    state.lockouts = 0;
                    state.locked_until = None;
                    Self::rekey(&mut state)
                };
                for id in self.uploads.cancel_all() {
                    self.emit(&FromServer::TransferEnd(id));
                }
                self.emit(&FromServer::Ready(ready));
                self.report_clients();
            }
            ToServer::Install(update) => {
                let mut state = self.state.lock().unwrap();
                if let Some(install) = state.installs.get_mut(&update.id) {
                    install.state = update.state;
                    install.message = update.message;
                }
            }
        }
    }

    /// Tells the Launcher the browsers connected, when that changed.
    fn report_clients(&self) {
        let mut state = self.state.lock().unwrap();
        let mut clients: Vec<Client> = state.clients.iter()
            .filter(|(_, c)| c.last.elapsed() < CONNECTED_FOR)
            .map(|(id, c)| Client { id: *id, agent: c.agent.clone(), queued_files: c.queued.0, queued_bytes: c.queued.1 })
            .collect();
        clients.sort_by_key(|c| c.id);
        if clients == state.reported {
            return;
        }
        state.reported = clients.clone();
        drop(state);
        self.emit(&FromServer::Clients(clients));
    }

    fn progress(&self, transfer: Transfer, force: bool) {
        {
            let mut state = self.state.lock().unwrap();
            let now = Instant::now();
            let due = state.progress.get(&transfer.id).is_none_or(|at| now.duration_since(*at) >= PROGRESS_EVERY);
            if !force && !due {
                return;
            }
            state.progress.insert(transfer.id.clone(), now);
        }
        self.emit(&FromServer::Transfer(transfer));
    }

    fn transfer_end(&self, id: &str) {
        self.state.lock().unwrap().progress.remove(id);
        self.emit(&FromServer::TransferEnd(id.to_string()));
    }

    fn place(&self, id: &str) -> Result<&Place, FsError> {
        let id = PlaceId::parse(id).ok_or_else(|| FsError::Invalid(format!("no place {id}")))?;
        self.places.iter().find(|p| p.id == id && p.present()).ok_or_else(|| FsError::NotFound("that place is not there".into()))
    }

    async fn handle(self: Arc<Self>, request: Request<Incoming>) -> Response<Body> {
        let host = request.headers().get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("").to_ascii_lowercase();
        if !self.state.lock().unwrap().hosts.contains(&host) {
            return text(StatusCode::MISDIRECTED_REQUEST, "This handheld does not answer to that name.");
        }
        let path = request.uri().path().to_string();
        let method = request.method().clone();
        match (&method, path.as_str()) {
            (&Method::GET, "/" | "/index.html") => return page(INDEX, "text/html; charset=utf-8"),
            (&Method::GET, "/app.js") => return page(SCRIPT, "text/javascript; charset=utf-8"),
            (&Method::GET, "/style.css") => return page(STYLE, "text/css; charset=utf-8"),
            _ => {}
        }
        if !path.starts_with("/api/") {
            return error(StatusCode::NOT_FOUND, &FsError::NotFound("no such page".into()));
        }
        let changes = !matches!(method, Method::GET | Method::HEAD);
        if changes {
            let origin = request.headers().get(header::ORIGIN).and_then(|o| o.to_str().ok()).unwrap_or("");
            if origin.to_ascii_lowercase() != format!("http://{host}") {
                return error(StatusCode::FORBIDDEN, &FsError::Forbidden("requests must come from the handheld's own page".into()));
            }
        }
        if method == Method::POST && path == "/api/pair" {
            return self.pair(request).await;
        }
        let Some(client) = self.client(request.headers()) else {
            return json_response(StatusCode::UNAUTHORIZED, json!({ "code": "pair", "message": "pair with the code on the handheld's screen" }));
        };
        let poll = request.headers().contains_key("x-gizlet-poll");
        self.touch(client, poll, queued(request.headers()));
        let query = Query::parse(request.uri().query().unwrap_or(""));
        let result = match (&method, path.as_str()) {
            (&Method::GET, "/api/places") => Ok(self.places_json()),
            (&Method::GET, "/api/list") => self.list(&query).await,
            (&Method::GET, "/api/file") => return self.download(&query, request.headers(), client).await,
            (&Method::GET, "/api/zip") => return self.zip(&query, client).await,
            (&Method::POST, "/api/uploads") => return self.start_upload(request, client).await,
            (_, p) if p.starts_with("/api/uploads/") => return self.upload(request, client).await,
            (&Method::POST, "/api/mkdir") => return self.mkdir(request).await,
            (&Method::POST, "/api/rename") => return self.rename(request).await,
            (&Method::POST, "/api/delete") => return self.delete(request).await,
            (&Method::POST, "/api/install") => return self.install(request, client).await,
            (&Method::GET, p) if p.starts_with("/api/install/") => self.install_state(&p["/api/install/".len()..], client),
            _ => Err(FsError::NotFound("no such request".into())),
        };
        match result {
            Ok(value) => json_response(StatusCode::OK, value),
            Err(e) => fs_error(&e),
        }
    }

    async fn pair(&self, request: Request<Incoming>) -> Response<Body> {
        #[derive(Deserialize)]
        struct Pair {
            key: Option<String>,
            code: Option<String>,
        }
        let agent = agent_label(request.headers().get(header::USER_AGENT).and_then(|v| v.to_str().ok()).unwrap_or(""));
        let pair: Pair = match read_json(request, 4096).await {
            Ok(pair) => pair,
            Err(response) => return response,
        };
        enum Outcome {
            Paired(String),
            Wrong(Option<u32>),
            Rekeyed(Ready, u64),
            Wait(u64),
        }
        let outcome = {
            let mut state = self.state.lock().unwrap();
            let now = Instant::now();
            let wait = state.locked_until.filter(|until| *until > now).map(|until| until.duration_since(now).as_secs().max(1));
            let right = match (&pair.key, &pair.code, wait) {
                (Some(key), _, _) => Some(same(key.as_bytes(), state.key.as_bytes())),
                (None, Some(_), Some(_)) => None,
                (None, Some(code), None) => Some(same(code.trim().replace(' ', "").as_bytes(), state.code.as_bytes())),
                (None, None, _) => Some(false),
            };
            match right {
                None => Outcome::Wait(wait.unwrap_or(1)),
                Some(true) => {
                    // Someone who can see the screen: wrong tries start over.
                    state.failures = 0;
                    if pair.key.is_none() {
                        state.lockouts = 0;
                    }
                    let token = hex(&random(16));
                    let id = state.next_client;
                    state.next_client += 1;
                    if state.sessions.len() >= MAX_SESSIONS {
                        let oldest = state.sessions.iter().min_by_key(|(_, id)| **id).map(|(t, _)| t.clone());
                        if let Some(oldest) = oldest {
                            let id = state.sessions.remove(&oldest);
                            id.and_then(|id| state.clients.remove(&id));
                        }
                    }
                    state.sessions.insert(token.clone(), id);
                    state.clients.insert(id, ClientState { agent, last: Instant::now(), queued: (0, 0) });
                    Outcome::Paired(token)
                }
                Some(false) if pair.key.is_some() => Outcome::Wrong(None),
                Some(false) => {
                    state.failures += 1;
                    if state.failures >= PAIR_TRIES {
                        state.lockouts += 1;
                        let wait = lockout(state.lockouts);
                        state.locked_until = Some(now + wait);
                        Outcome::Rekeyed(Self::rekey(&mut state), wait.as_secs())
                    } else {
                        Outcome::Wrong(Some(PAIR_TRIES - state.failures))
                    }
                }
            }
        };
        match outcome {
            Outcome::Paired(token) => {
                self.report_clients();
                self.activity();
                let mut response = empty(StatusCode::NO_CONTENT);
                let cookie = format!("{COOKIE}={token}; HttpOnly; SameSite=Strict; Path=/");
                response.headers_mut().insert(header::SET_COOKIE, HeaderValue::from_str(&cookie).unwrap());
                response
            }
            Outcome::Rekeyed(ready, wait) => {
                self.emit(&FromServer::Ready(ready));
                json_response(StatusCode::UNAUTHORIZED, json!({ "code": "pair_reset", "message": "too many wrong tries: the handheld shows a new code", "retry_after": wait }))
            }
            Outcome::Wait(wait) => {
                let mut response = json_response(StatusCode::TOO_MANY_REQUESTS, json!({ "code": "pair_wait", "message": "too many wrong tries: wait, then enter the code on the handheld's screen", "retry_after": wait }));
                response.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from(wait));
                response
            }
            Outcome::Wrong(left) => {
                let mut body = json!({ "code": "pair", "message": if left.is_some() { "wrong code" } else { "this QR code is no longer valid" } });
                if let Some(left) = left {
                    body["tries_left"] = json!(left);
                }
                json_response(StatusCode::UNAUTHORIZED, body)
            }
        }
    }

    fn client(&self, headers: &HeaderMap) -> Option<u64> {
        let state = self.state.lock().unwrap();
        headers.get_all(header::COOKIE).iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(';'))
            .filter_map(|pair| pair.trim().strip_prefix(COOKIE).and_then(|rest| rest.strip_prefix('=')))
            .find_map(|token| state.sessions.get(token).copied())
    }

    fn touch(&self, client: u64, poll: bool, queued: Option<(u64, u64)>) {
        {
            let mut state = self.state.lock().unwrap();
            if let Some(c) = state.clients.get_mut(&client) {
                c.last = Instant::now();
                if let Some(queued) = queued {
                    c.queued = queued;
                }
            }
        }
        self.report_clients();
        if !poll {
            self.activity();
        }
    }

    fn activity(&self) {
        {
            let mut state = self.state.lock().unwrap();
            if state.activity.is_some_and(|at| at.elapsed() < ACTIVITY_EVERY) {
                return;
            }
            state.activity = Some(Instant::now());
        }
        self.emit(&FromServer::Activity);
    }

    fn places_json(&self) -> serde_json::Value {
        let places: Vec<serde_json::Value> = self.places.iter().filter(|p| p.present()).filter_map(|place| {
            let space = place.space().ok()?;
            let mut value = json!({
                "id": place.id.word(),
                "fs": space.kind.label(),
                "free": space.free.saturating_sub(place.reserve),
                "total": space.total,
            });
            if let Some(max) = space.kind.max_file() {
                value["max_file"] = json!(max);
            }
            Some(value)
        }).collect();
        json!({ "device": self.hello.device, "profile": self.hello.profile, "places": places })
    }

    async fn list(&self, query: &Query) -> Result<serde_json::Value, FsError> {
        let place = self.place(query.get("place"))?.clone();
        let parts = fs::split(query.get("path"))?;
        blocking(move || {
            let dir = place.open_dir(&parts)?;
            let entries = fs::list(dir.as_raw_fd()).map_err(|e| FsError::from_io(e, &fs::shown(&parts)))?;
            Ok(json!({ "entries": entries }))
        })
        .await
    }

    async fn download(self: &Arc<Self>, query: &Query, headers: &HeaderMap, client: u64) -> Response<Body> {
        let place = match self.place(query.get("place")) {
            Ok(place) => place.clone(),
            Err(e) => return fs_error(&e),
        };
        let path = query.get("path").to_string();
        let parts = match fs::split(&path) {
            Ok(parts) if !parts.is_empty() => parts,
            Ok(_) => return fs_error(&FsError::Invalid("no file named".into())),
            Err(e) => return fs_error(&e),
        };
        let opened = blocking({
            let (place, parts) = (place.clone(), parts.clone());
            move || place.open_file(&parts)
        })
        .await;
        let (file, stat) = match opened {
            Ok(opened) => opened,
            Err(e) => return fs_error(&e),
        };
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
        let name = parts.last().cloned().unwrap_or_default();
        let inline = query.get("inline") == "1";
        let (tx, rx) = tokio::sync::mpsc::channel::<Bytes>(4);
        let id = format!("d{}", hex(&random(6)));
        let server = self.clone();
        let place_id = place.id;
        std::thread::spawn(move || {
            let mut offset = start;
            let mut buf = vec![0u8; READ_BLOCK];
            let report = |done: u64, force: bool| {
                server.progress(Transfer { id: id.clone(), dir: Direction::Down, place: place_id, path: path.clone(), done, total: end - start, client }, force)
            };
            report(0, true);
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
                report(offset - start, false);
            }
            server.transfer_end(&id);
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

    async fn zip(self: &Arc<Self>, query: &Query, client: u64) -> Response<Body> {
        let place = match self.place(query.get("place")) {
            Ok(place) => place.clone(),
            Err(e) => return fs_error(&e),
        };
        let mut items = Vec::new();
        for p in query.all("p") {
            match fs::split(p) {
                Ok(parts) if !parts.is_empty() => items.push(parts),
                Ok(_) => return fs_error(&FsError::Forbidden("a place cannot be downloaded whole".into())),
                Err(e) => return fs_error(&e),
            }
        }
        if items.is_empty() {
            return fs_error(&FsError::Invalid("nothing chosen".into()));
        }
        // Everything is checked, and its size added up, before the archive starts.
        let checked = blocking({
            let (place, items) = (place.clone(), items.clone());
            move || {
                let mut total = 0;
                for parts in &items {
                    let (name, folder) = parts.split_last().unwrap();
                    let dir = place.open_dir(folder)?;
                    let stat = fs::stat_at(dir.as_raw_fd(), name).map_err(|e| FsError::from_io(e, &fs::shown(parts)))?;
                    if !stat.dir && !stat.file {
                        return Err(FsError::Forbidden(format!("{} is not a folder or a regular file", fs::shown(parts))));
                    }
                    total += tree_size(dir.as_raw_fd(), name);
                }
                Ok(total)
            }
        })
        .await;
        let total = match checked {
            Ok(total) => total,
            Err(e) => return fs_error(&e),
        };
        let mut name = query.get("name").trim().to_string();
        if name.is_empty() || name.contains('/') {
            name = if items.len() == 1 { items[0].last().unwrap().clone() } else { "gizlet".into() };
        }
        let file_name = format!("{name}.zip");
        let (tx, rx) = tokio::sync::mpsc::channel::<Bytes>(4);
        let id = format!("z{}", hex(&random(6)));
        let server = self.clone();
        let shown = file_name.clone();
        std::thread::spawn(move || {
            let mut done = 0u64;
            server.progress(Transfer { id: id.clone(), dir: Direction::Down, place: place.id, path: shown.clone(), done: 0, total, client }, true);
            let mut report = |n: u64| {
                done += n;
                server.progress(Transfer { id: id.clone(), dir: Direction::Down, place: place.id, path: shown.clone(), done, total, client }, false);
            };
            let mut zip = ZipWriter::new(Channel::new(tx));
            let mut result = Ok(());
            for parts in &items {
                let (name, folder) = parts.split_last().unwrap();
                result = place.open_dir(folder).map_err(|e| std::io::Error::other(e.message().to_string()))
                    .and_then(|dir| add_tree(&mut zip, dir.as_raw_fd(), name, name, &mut report));
                if result.is_err() {
                    break;
                }
            }
            if result.is_ok() {
                let _ = zip.finish();
            }
            server.transfer_end(&id);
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
            place: String,
            path: String,
            size: u64,
            #[serde(default)]
            replace: bool,
            #[serde(default)]
            queued: Option<Queued>,
        }
        #[derive(Deserialize)]
        struct Queued {
            files: u64,
            bytes: u64,
        }
        let start: Start = match read_json(request, 64 * 1024).await {
            Ok(start) => start,
            Err(response) => return response,
        };
        if let Some(q) = &start.queued {
            self.touch(client, false, Some((q.files, q.bytes)));
        }
        let place = match self.place(&start.place) {
            Ok(place) => place.clone(),
            Err(e) => return fs_error(&e),
        };
        let server = self.clone();
        let path = start.path.clone();
        let created = blocking(move || server.uploads.create(&place, &path, start.size, start.replace, client)).await;
        let created = match created {
            Ok(created) => created,
            Err(e) => return fs_error(&e),
        };
        let upload = &created.upload;
        if created.done {
            self.emit(&FromServer::Received(Received { place: upload.place, path: upload.path.clone(), size: 0 }));
            return json_response(StatusCode::CREATED, json!({ "id": upload.id, "offset": 0, "done": true }));
        }
        self.progress(Transfer { id: upload.id.clone(), dir: Direction::Up, place: upload.place, path: upload.path.clone(), done: 0, total: upload.size, client }, true);
        json_response(StatusCode::CREATED, json!({ "id": upload.id, "offset": 0 }))
    }

    async fn upload(self: &Arc<Self>, request: Request<Incoming>, client: u64) -> Response<Body> {
        let id = request.uri().path()["/api/uploads/".len()..].to_string();
        let Some(upload) = self.uploads.get(&id).filter(|u| u.client == client) else {
            // The reply to the last chunk may have been lost: a finished upload still says so.
            return match (self.uploads.completed(&id, client), request.method()) {
                (Some(size), &Method::GET | &Method::PUT) => json_response(StatusCode::OK, json!({ "offset": size, "done": true })),
                (Some(_), &Method::DELETE) => empty(StatusCode::NO_CONTENT),
                _ => fs_error(&FsError::NotFound("no such upload".into())),
            };
        };
        match *request.method() {
            Method::GET => json_response(StatusCode::OK, json!({ "offset": upload.offset() })),
            Method::DELETE => {
                self.uploads.cancel(&id);
                self.transfer_end(&id);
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
                // The handheld follows the bytes as they arrive, not only whole chunks.
                let (path, place, progress_id) = (upload.path.clone(), upload.place, id.clone());
                let server = self.clone();
                let report = move |got: u64| {
                    server.progress(Transfer { id: progress_id.clone(), dir: Direction::Up, place, path: path.clone(), done: start + got, total, client }, false)
                };
                let data = match read_body(request.into_body(), length, report).await {
                    Some(data) => data,
                    None => return fs_error(&FsError::Invalid("the chunk did not arrive whole".into())),
                };
                match upload.write(start, data).await {
                    Ok((offset, done)) => {
                        let transfer = Transfer { id: id.clone(), dir: Direction::Up, place: upload.place, path: upload.path.clone(), done: offset, total, client };
                        self.progress(transfer, done);
                        if done {
                            self.uploads.finished(&id);
                            self.emit(&FromServer::Received(Received { place: upload.place, path: upload.path.clone(), size: total }));
                            self.transfer_end(&id);
                            json_response(StatusCode::OK, json!({ "offset": offset, "done": true }))
                        } else {
                            json_response(StatusCode::OK, json!({ "offset": offset }))
                        }
                    }
                    Err(WriteError::Offset(offset)) => json_response(StatusCode::CONFLICT, json!({ "code": "offset", "message": "the upload is elsewhere", "offset": offset })),
                    Err(WriteError::Fs(e)) => {
                        // A full card or a name taken in the meantime will not get better.
                        if matches!(e, FsError::Space(_) | FsError::Exists(_) | FsError::TooLarge(_)) {
                            self.uploads.cancel(&id);
                            self.transfer_end(&id);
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
            place: String,
            path: String,
        }
        let body: Mkdir = match read_json(request, 64 * 1024).await {
            Ok(body) => body,
            Err(response) => return response,
        };
        let place = match self.place(&body.place) {
            Ok(place) => place.clone(),
            Err(e) => return fs_error(&e),
        };
        let result = blocking(move || {
            let parts = fs::split(&body.path)?;
            let (name, folder) = parts.split_last().ok_or_else(|| FsError::Invalid("no folder named".into()))?;
            let dir = place.open_dir(folder)?;
            fs::check_name(place.space()?.kind, name)?;
            if fs::stat_at(dir.as_raw_fd(), name).is_ok() {
                return Err(FsError::Exists(format!("{} already exists", body.path)));
            }
            fs::mkdir_at(dir.as_raw_fd(), name).map_err(|e| FsError::from_io(e, &body.path))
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
            place: String,
            path: String,
            name: String,
        }
        let body: Rename = match read_json(request, 64 * 1024).await {
            Ok(body) => body,
            Err(response) => return response,
        };
        let place = match self.place(&body.place) {
            Ok(place) => place.clone(),
            Err(e) => return fs_error(&e),
        };
        let result = blocking(move || {
            let parts = fs::split(&body.path)?;
            let (old, folder) = parts.split_last().ok_or_else(|| FsError::Forbidden("a place cannot be renamed".into()))?;
            if old.ends_with(fs::PART_SUFFIX) {
                return Err(FsError::NotFound(format!("{} does not exist", body.path)));
            }
            let dir = place.open_dir(folder)?;
            fs::check_name(place.space()?.kind, &body.name)?;
            if *old == body.name {
                return Ok(());
            }
            let source = fs::stat_at(dir.as_raw_fd(), old).map_err(|e| FsError::from_io(e, &body.path))?;
            if !source.dir && !source.file {
                return Err(FsError::Forbidden(format!("{} is not a folder or a regular file", body.path)));
            }
            // A case-insensitive card finds the file itself under its new case.
            if let Ok(existing) = fs::stat_at(dir.as_raw_fd(), &body.name) {
                if (existing.dev, existing.ino) != (source.dev, source.ino) {
                    return Err(FsError::Exists(format!("{} already exists", body.name)));
                }
            }
            fs::rename_at(dir.as_raw_fd(), old, &body.name).map_err(|e| FsError::from_io(e, &body.path))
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
            place: String,
            paths: Vec<String>,
        }
        let body: Delete = match read_json(request, 1 << 20).await {
            Ok(body) => body,
            Err(response) => return response,
        };
        let place = match self.place(&body.place) {
            Ok(place) => place.clone(),
            Err(e) => return fs_error(&e),
        };
        let result = blocking(move || {
            let mut deleted = 0;
            for path in &body.paths {
                let parts = fs::split(path)?;
                let (name, folder) = parts.split_last().ok_or_else(|| FsError::Forbidden("a place cannot be deleted".into()))?;
                let dir = place.open_dir(folder)?;
                fs::remove(dir.as_raw_fd(), name).map_err(|e| FsError::from_io(e, path))?;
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

    async fn install(&self, request: Request<Incoming>, client: u64) -> Response<Body> {
        #[derive(Deserialize)]
        struct Ask {
            place: String,
            path: String,
        }
        let body: Ask = match read_json(request, 64 * 1024).await {
            Ok(body) => body,
            Err(response) => return response,
        };
        let place = match self.place(&body.place) {
            Ok(place) => place.clone(),
            Err(e) => return fs_error(&e),
        };
        let path = body.path.clone();
        let checked = blocking(move || {
            let parts = fs::split(&path)?;
            if !parts.last().is_some_and(|name| name.to_ascii_lowercase().ends_with(".gzl")) {
                return Err(FsError::Invalid(format!("{path} is not a .gzl package")));
            }
            place.open_file(&parts).map(|_| ())
        })
        .await;
        if let Err(e) = checked {
            return fs_error(&e);
        }
        let id = {
            let mut state = self.state.lock().unwrap();
            if state.installs.values().filter(|i| !i.state.finished()).count() >= MAX_INSTALLS {
                return fs_error(&FsError::Invalid("too many installs are waiting on the handheld".into()));
            }
            let id = format!("i{}", state.next_install);
            state.next_install += 1;
            state.installs.insert(id.clone(), Install { state: InstallPhase::Confirm, message: None, client });
            id
        };
        let place = PlaceId::parse(&body.place).unwrap_or(PlaceId::Home);
        self.emit(&FromServer::Install(InstallRequest { id: id.clone(), place, path: body.path, client }));
        json_response(StatusCode::ACCEPTED, json!({ "id": id, "state": "confirm" }))
    }

    fn install_state(&self, id: &str, client: u64) -> Result<serde_json::Value, FsError> {
        let state = self.state.lock().unwrap();
        let install = state.installs.get(id).filter(|i| i.client == client).ok_or_else(|| FsError::NotFound("no such install".into()))?;
        let mut value = json!({ "id": id, "state": install.state });
        if let Some(message) = &install.message {
            value["message"] = json!(message);
        }
        Ok(value)
    }
}

/// Bytes the archive of `name` in `dir` will carry.
fn tree_size(dir: i32, name: &str) -> u64 {
    let Ok(stat) = fs::stat_at(dir, name) else { return 0 };
    if stat.file {
        return stat.size;
    }
    if !stat.dir {
        return 0;
    }
    let Ok(sub) = fs::open_at(dir, name, libc::O_DIRECTORY | libc::O_NOFOLLOW) else { return 0 };
    fs::names(sub.as_raw_fd()).unwrap_or_default().iter().map(|child| tree_size(sub.as_raw_fd(), child)).sum()
}

/// Adds `name` in `dir` to the archive as `zip_name`: a file, or a folder with everything in it.
fn add_tree<W: Write>(zip: &mut ZipWriter<W>, dir: i32, name: &str, zip_name: &str, report: &mut dyn FnMut(u64)) -> std::io::Result<()> {
    if name.ends_with(fs::PART_SUFFIX) {
        return Ok(());
    }
    let stat = fs::stat_at(dir, name)?;
    if stat.dir {
        zip.add_dir(zip_name, stat.modified)?;
        let sub = fs::open_at(dir, name, libc::O_DIRECTORY | libc::O_NOFOLLOW)?;
        let mut children = fs::names(sub.as_raw_fd())?;
        children.sort();
        for child in children {
            add_tree(zip, sub.as_raw_fd(), &child, &format!("{zip_name}/{child}"), report)?;
        }
    } else if stat.file {
        let fd = fs::open_at(dir, name, libc::O_NOFOLLOW | libc::O_NONBLOCK)?;
        let opened = fs::fstat(fd.as_raw_fd())?;
        if !opened.file {
            return Ok(());
        }
        let mut file = std::fs::File::from(fd);
        zip.add_file(zip_name, opened.modified, opened.size, &mut file, report)?;
    }
    Ok(())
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

/// `X-Gizlet-Queued: FILES BYTES`.
fn queued(headers: &HeaderMap) -> Option<(u64, u64)> {
    let value = headers.get("x-gizlet-queued")?.to_str().ok()?;
    let (files, bytes) = value.trim().split_once(' ')?;
    Some((files.parse().ok()?, bytes.trim().parse().ok()?))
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
    let body = Limited::new(request.into_body(), limit).collect().await
        .map_err(|_| fs_error(&FsError::Invalid("the request is too large or did not arrive".into())))?;
    serde_json::from_slice(&body.to_bytes()).map_err(|e| fs_error(&FsError::Invalid(format!("cannot read the request: {e}"))))
}

/// Compares secrets in time that does not depend on where they differ.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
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

fn text(status: StatusCode, message: &'static str) -> Response<Body> {
    let mut response = Response::new(full(message));
    *response.status_mut() = status;
    response.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain; charset=utf-8"));
    response
}

fn page(body: &'static str, kind: &'static str) -> Response<Body> {
    let mut response = Response::new(full(body));
    let h = response.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(kind));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'self'; img-src 'self' data: blob:; media-src 'self' blob:; style-src 'self' 'unsafe-inline'; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'"),
    );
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
    fn wrong_codes_wait_longer_each_time_up_to_ten_minutes() {
        let waits: Vec<u64> = (1..=8).map(|n| lockout(n).as_secs()).collect();
        assert_eq!(waits, [30, 60, 120, 240, 480, 600, 600, 600]);
    }

    #[test]
    fn queries_and_headers_decode() {
        let q = Query::parse("place=tf2&path=roms%2Fgba%2F%E5%B0%8F.gba&p=a&p=b+c");
        assert_eq!(q.get("path"), "roms/gba/小.gba");
        assert_eq!(q.all("p").collect::<Vec<_>>(), ["a", "b c"]);
        assert_eq!(q.get("missing"), "");
        assert_eq!(decode("100%"), "100%");
        assert_eq!(decode("%zz"), "%zz");
        let mut headers = HeaderMap::new();
        headers.insert("x-gizlet-queued", HeaderValue::from_static("3 25165824"));
        assert_eq!(queued(&headers), Some((3, 25_165_824)));
        assert_eq!(disposition("attachment", "小王子.zip").to_str().unwrap(), "attachment; filename=\"___.zip\"; filename*=UTF-8''%E5%B0%8F%E7%8E%8B%E5%AD%90.zip");
        assert_eq!(media_type("page.html"), "application/octet-stream");
        assert_eq!(media_type("icon.SVG"), "application/octet-stream");
        assert_eq!(media_type("trip.MP4"), "video/mp4");
        assert!(same(b"482913", b"482913") && !same(b"482913", b"482914") && !same(b"48", b"482913"));
    }
}
