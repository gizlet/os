//! The service's HTTP server: hyper on one tokio thread, with file work,
//! installs and commands on blocking threads.
//!
//! There is no sign-in: while the switch is on, anyone on the network may use
//! every request. Web pages elsewhere cannot:
//! - `Host` must name the handheld as no other site can: an IP address,
//!   `localhost`, or its own name, alone or with `.local` (421 otherwise), so
//!   a site that points its own name at the handheld (DNS rebinding) is refused.
//! - A request that changes something and names another page as its
//!   `Origin` is refused; `curl` and other tools send no `Origin` and are served.

use super::awake::Awake;
use super::fs::{self, FsError, Root};
use super::upload::{Uploads, WriteError, ABANDONED, CHUNK};
use super::zip::ZipWriter;
use super::{logs, programs, system, Notice, NoticeEvent, Status};
use crate::apps::Library;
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
use std::convert::Infallible;
use std::io::{BufRead, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;

type Error = Box<dyn std::error::Error + Send + Sync>;
type Body = UnsyncBoxBody<Bytes, Error>;

const INDEX: &str = include_str!("web/index.html");
const SCRIPT: &str = include_str!("web/app.js");
const STYLE: &str = include_str!("web/style.css");

const MAX_CONNECTIONS: usize = 64;
/// How long a chunk's body may pause before the request is dropped.
const BODY_IDLE: Duration = Duration::from_secs(30);
/// How long a JSON request's body may take, so requests that never send one
/// cannot hold the connections.
const JSON_BODY: Duration = Duration::from_secs(10);
const READ_BLOCK: usize = 256 * 1024;
/// How often a followed log says it is still there when nothing is logged.
const LOG_KEEPALIVE: Duration = Duration::from_secs(15);

/// Serves until SIGTERM, then deletes unfinished uploads.
pub fn serve(prefix: PathBuf) -> Result<(), String> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| format!("cannot start: {e}"))?;
    let server = runtime.block_on(async move {
        let (listener, port) = bind().await?;
        let server = Arc::new(Server::new(prefix, port));
        server.write_status()?;
        // What a service before this one left on its way to being installed.
        let _ = std::fs::remove_dir_all(super::uploads_dir(&server.prefix));
        eprintln!("gizlet remote: serving on port {port}");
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
                    let Ok(permit) = connections.clone().try_acquire_owned() else {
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
                _ = tick.tick() => {
                    server.awake.tick();
                    for id in server.uploads.expire(ABANDONED) {
                        eprintln!("gizlet remote: cancelled the upload {id}, which nothing came for");
                    }
                }
                () = &mut stop => break,
            }
        }
        server.uploads.cancel_all();
        Ok::<_, String>(server)
    })?;
    // Dropping the runtime waits for the installs and updates still running.
    // Only then is the status gone, so no other page starts (and empties
    // remote-uploads) while this one still uses it.
    drop(runtime);
    server.remove_status();
    Ok(())
}

/// Port 80 where it can, so the address has no port; else 8080, else any.
/// `GIZLET_REMOTE_PORT` chooses one (0 for any free port), and
/// `GIZLET_REMOTE_HOST` one address to listen on, such as `127.0.0.1` for
/// tests and previews that should not reach the network.
async fn bind() -> Result<(TcpListener, u16), String> {
    let chosen: Option<u16> = std::env::var("GIZLET_REMOTE_PORT").ok().and_then(|p| p.parse().ok());
    let ports: &[u16] = if cfg!(feature = "gizlet-os") { &[80, 8080, 0] } else { &[8080, 8081, 0] };
    let ports = chosen.as_ref().map(std::slice::from_ref).unwrap_or(ports);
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

pub struct Server {
    prefix: PathBuf,
    root: Root,
    port: u16,
    uploads: Uploads,
    awake: Arc<Awake>,
    /// Held by installs, removals and updates, which run one at a time.
    jobs: Mutex<()>,
}

impl Server {
    fn new(prefix: PathBuf, port: u16) -> Server {
        let data = if cfg!(feature = "gizlet-os") { PathBuf::from(crate::profiles::DATA_ROOT) } else { prefix.clone() };
        Server {
            root: Root::new(PathBuf::from("/")).reserving(&data),
            prefix,
            port,
            uploads: Uploads::default(),
            awake: Arc::new(Awake::default()),
            jobs: Mutex::new(()),
        }
    }

    fn library(&self) -> Library {
        Library::new(self.prefix.clone())
    }

    fn write_status(&self) -> Result<(), String> {
        let path = Status::path(&self.prefix);
        let status = Status { port: self.port, pid: std::process::id() };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        crate::write_atomic(&path, &serde_json::to_vec(&status).unwrap_or_default()).map_err(|e| format!("{}: {e}", path.display()))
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
            let _ = crate::write_atomic(&path, &bytes);
        }
    }

    /// The folders the page offers first: on Gizlet OS the home folder, the
    /// TF2 card while mounted, the current profile, the device's data and `/`.
    fn places(&self) -> Vec<serde_json::Value> {
        let mut places = Vec::new();
        if cfg!(feature = "gizlet-os") {
            places.push(json!({ "id": "home", "path": "/home" }));
            if let Some(card) = super::tf2_mount(&self.prefix).filter(|card| fs::mounted(card)) {
                places.push(json!({ "id": "tf2", "path": card }));
            }
            places.push(json!({ "id": "profile", "path": crate::profiles::MOUNT }));
            places.push(json!({ "id": "device", "path": "/data/device" }));
        } else {
            let profile = self.library().profile().to_path_buf();
            places.push(json!({ "id": "home", "path": profile.join("home") }));
            places.push(json!({ "id": "profile", "path": profile }));
            places.push(json!({ "id": "device", "path": self.prefix.join("device") }));
        }
        places.push(json!({ "id": "root", "path": "/" }));
        places
    }

    async fn handle(self: Arc<Self>, request: Request<Incoming>) -> Response<Body> {
        let host = request.headers().get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("");
        if !trusted_host(host, &crate::machine::hostname()) {
            return json_response(StatusCode::MISDIRECTED_REQUEST, json!({ "code": "host", "message": "open the handheld at its address or NAME.local" }));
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
            return fs_error(&FsError::NotFound("no such page".into()));
        }
        if !matches!(method, Method::GET | Method::HEAD) && !same_origin(request.headers()) {
            return fs_error(&FsError::Forbidden("requests that change something must come from the handheld's own page".into()));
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
            (&Method::GET, ["logs"]) => self.logs(&query),
            _ => fs_error(&FsError::NotFound("no such request".into())),
        }
    }

    async fn info(self: &Arc<Self>) -> Response<Body> {
        let server = self.clone();
        outcome(blocking(move || {
            let hostname = crate::machine::hostname();
            let status = Status { port: server.port, pid: std::process::id() };
            let (urls, local) = super::urls(&status, &hostname);
            Ok(json!({
                "device": hostname,
                "urls": urls,
                "local": local,
                "places": server.places(),
                "uploads": super::uploads_dir(&server.prefix),
                "system": system::info(&server.prefix, super::tf2_mount(&server.prefix).as_deref()),
            }))
        }).await)
    }

    async fn list(&self, query: &Query) -> Response<Body> {
        let root = self.root.clone();
        let path = query.get("path").to_string();
        outcome(blocking(move || {
            let parts = fs::split(&path)?;
            let dir = root.open_dir(&parts)?;
            let entries = fs::list(dir.as_raw_fd()).map_err(|e| FsError::from_io(e, &fs::shown(&parts)))?;
            let space = fs::space_of(dir.as_raw_fd()).ok();
            let mut out = json!({ "path": fs::shown(&parts), "entries": entries });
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
        let parts = match fs::split(query.get("path")) {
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
        if fs::size_unknown(&file, &stat) {
            let shown = fs::shown(&parts);
            let data = match blocking(move || fs::read_whole(&mut file).map_err(|e| FsError::from_io(e, &shown))).await {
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
            match fs::split(p) {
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
                    let stat = fs::stat_follow(dir.as_raw_fd(), name).map_err(|e| FsError::from_io(e, &fs::shown(parts)))?;
                    if !stat.dir && !stat.file {
                        return Err(FsError::Forbidden(format!("{} is not a folder or a regular file", fs::shown(parts))));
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
            let parts = fs::split(&body.path)?;
            let (name, folder) = parts.split_last().ok_or_else(|| FsError::Exists("/ already exists".into()))?;
            let dir = root.open_dir(folder)?;
            let kind = fs::space_of(dir.as_raw_fd()).map(|s| s.kind).unwrap_or(fs::FsKind::Other);
            fs::check_name(kind, name)?;
            if fs::stat_at(dir.as_raw_fd(), name).is_ok() {
                return Err(FsError::Exists(format!("{} already exists", fs::shown(&parts))));
            }
            fs::mkdir_at(dir.as_raw_fd(), name).map_err(|e| FsError::from_io(e, &fs::shown(&parts)))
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
            let parts = fs::split(&body.path)?;
            let (old, folder) = parts.split_last().ok_or_else(|| FsError::Forbidden("/ cannot be renamed".into()))?;
            let what = fs::shown(&parts);
            if old.ends_with(fs::PART_SUFFIX) {
                return Err(FsError::NotFound(format!("{what} does not exist")));
            }
            let dir = root.open_dir(folder)?;
            let kind = fs::space_of(dir.as_raw_fd()).map(|s| s.kind).unwrap_or(fs::FsKind::Other);
            fs::check_name(kind, &body.name)?;
            if *old == body.name {
                return Ok(());
            }
            fs::rename_entry(dir.as_raw_fd(), old, &body.name, &what)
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
                let parts = fs::split(path)?;
                let (name, folder) = parts.split_last().ok_or_else(|| FsError::Forbidden("/ cannot be deleted".into()))?;
                let dir = root.open_dir(folder)?;
                fs::remove(dir.as_raw_fd(), name).map_err(|e| match e.raw_os_error() {
                    Some(libc::EBUSY) => FsError::Forbidden(format!("{} is on another filesystem mounted there: delete what is inside it instead", fs::shown(&parts))),
                    _ => FsError::from_io(e, &fs::shown(&parts)),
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
        let parts = fs::split(&body.path).map_err(|e| fs_error(&e))?;
        let root = self.root.clone();
        let checked = blocking({
            let parts = parts.clone();
            move || root.open_file(&parts).map(|_| ())
        }).await;
        checked.map_err(|e| fs_error(&e))?;
        Ok(Path::new("/").join(parts.join("/")))
    }

    /// Deletes `file` if it was uploaded only to be installed, with the
    /// folder of its own the page put it in.
    fn used(&self, file: &Path) {
        let uploads = super::uploads_dir(&self.prefix);
        let Ok(inside) = file.strip_prefix(&uploads) else { return };
        match inside.components().count() {
            1 => {
                let _ = std::fs::remove_file(file);
            }
            2 => {
                let _ = std::fs::remove_file(file);
                if let Some(folder) = file.parent() {
                    let _ = std::fs::remove_dir(folder);
                }
            }
            _ => {}
        }
    }

    async fn install(self: &Arc<Self>, request: Request<Incoming>) -> Response<Body> {
        let file = match self.file_to_use(request).await {
            Ok(file) => file,
            Err(response) => return response,
        };
        let server = self.clone();
        let result = blocking(move || {
            let _busy = server.awake.hold();
            let _job = server.jobs.lock().unwrap();
            let result = programs::install(&server.library(), &file);
            server.used(&file);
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
                    "kind": crate::apps::kind_word(installed.kind),
                    "updated": installed.updated,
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
fn same_origin(headers: &HeaderMap) -> bool {
    let Some(origin) = headers.get(header::ORIGIN).and_then(|o| o.to_str().ok()) else { return true };
    let host = headers.get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("");
    origin.eq_ignore_ascii_case(&format!("http://{host}"))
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

/// Adds `name` in `dir` to the archive as `zip_name`: a file, or a folder
/// with everything in it. The item chosen may be a link; links inside are left out.
fn add_tree<W: Write>(zip: &mut ZipWriter<W>, dir: i32, name: &str, zip_name: &str, report: &mut dyn FnMut(u64)) -> std::io::Result<()> {
    add_item(zip, dir, std::ffi::OsStr::new(name), zip_name, report, true)
}

/// Names inside go by what the filesystem has, so none is left out; one that
/// is not UTF-8 is written into the archive with U+FFFD where it is not.
fn add_item<W: Write>(zip: &mut ZipWriter<W>, dir: i32, name: &std::ffi::OsStr, zip_name: &str, report: &mut dyn FnMut(u64), top: bool) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    if name.as_bytes().ends_with(fs::PART_SUFFIX.as_bytes()) {
        return Ok(());
    }
    let (stat, nofollow) = if top { (fs::stat_follow(dir, name)?, 0) } else { (fs::stat_at(dir, name)?, libc::O_NOFOLLOW) };
    if stat.dir {
        zip.add_dir(zip_name, stat.modified)?;
        let sub = fs::open_at(dir, name, libc::O_DIRECTORY | nofollow)?;
        for (child, shown) in archive_names(fs::names_raw(sub.as_raw_fd())?) {
            add_item(zip, sub.as_raw_fd(), &child, &format!("{zip_name}/{shown}"), report, false)?;
        }
    } else if stat.file {
        let fd = fs::open_at(dir, name, nofollow | libc::O_NONBLOCK)?;
        let opened = fs::fstat(fd.as_raw_fd())?;
        if !opened.file {
            return Ok(());
        }
        let mut file = std::fs::File::from(fd);
        if fs::size_unknown(&file, &opened) {
            // A `/proc` or `/sys` file: as much as reading it gives.
            let data = fs::read_whole(&mut file)?;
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
        assert!(same_origin(&headers), "curl names no page");
        headers.insert(header::ORIGIN, HeaderValue::from_static("http://192.168.1.23"));
        assert!(same_origin(&headers));
        headers.insert(header::ORIGIN, HeaderValue::from_static("https://example.com"));
        assert!(!same_origin(&headers));
        headers.insert(header::ORIGIN, HeaderValue::from_static("null"));
        assert!(!same_origin(&headers));
    }
}
