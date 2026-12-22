//! The gateway's server: HTTP/1.1 on loopback with hyper, forwarding to the
//! official site with reqwest, on one tokio thread.
//!
//! - Only requests addressed to [`HOST`] are answered, so a web page cannot
//!   reach the gateway through DNS rebinding, and none that a browser sent
//!   for a page (`Origin`, `Sec-Fetch-Site`). Apps' `Authorization` is ignored.
//! - Streams pass through as they arrive, both ways: SSE replies chunk by
//!   chunk, a transcription's upload as the app sends it.
//! - When an app disconnects, its request's future is dropped and with it the
//!   site's request, also before the first token, so nothing goes on
//!   generating or costing.
//! - At most [`Config::max_calls`] requests to the site run at once; the rest wait.
//! - On SIGTERM it stops accepting, lets running requests finish for a few
//!   seconds and then ends them.

#[cfg(test)]
use super::message_language;
use super::{message, message_language_in, AiSettings, HOST};
use crate::apps::Library;
use crate::store::Store;
use bytes::Bytes;
use futures_util::StreamExt;
use http_body_util::{combinators::UnsyncBoxBody, BodyExt, BodyStream, Full, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::header::{self, HeaderValue};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use hyper_util::server::graceful::GracefulShutdown;
use std::convert::Infallible;
use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::TcpListener;
use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore};

type Error = Box<dyn std::error::Error + Send + Sync>;
/// A response body the gateway sends: a fixed one, or the site's as it arrives.
pub type Body = UnsyncBoxBody<Bytes, Error>;

/// How long a looked-up official site is used before looking again.
const SITE_TTL: Duration = Duration::from_secs(60);
/// How long running requests may go on after SIGTERM; systemd waits 15 seconds.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(10);
/// The most of an error answer from the site the gateway reads.
const ERROR_LIMIT: usize = 64 * 1024;

/// What the gateway serves and where it forwards.
#[derive(Clone, Debug)]
pub struct Config {
    /// The address it listens on, and the only `Host` it answers.
    pub host: String,
    /// The data root, for the switch, the session and the official site.
    pub prefix: PathBuf,
    /// Forward here instead of the official site (tests).
    pub upstream: Option<String>,
    /// The largest request body, but for a transcription's: the mirrors' 1 MiB.
    pub json_limit: u64,
    /// The largest transcription upload: the mirrors' 26 MiB.
    pub upload_limit: u64,
    pub max_calls: usize,
    pub connect_timeout: Duration,
    /// How long the site may take to start answering.
    pub response_timeout: Duration,
    /// How long the site may pause in the middle of an answer.
    pub read_timeout: Duration,
}

impl Config {
    pub fn new(prefix: PathBuf) -> Config {
        Config {
            host: HOST.into(),
            prefix,
            upstream: None,
            json_limit: 1 << 20,
            upload_limit: 26 << 20,
            max_calls: 8,
            connect_timeout: Duration::from_secs(10),
            response_timeout: Duration::from_secs(180),
            read_timeout: Duration::from_secs(120),
        }
    }
}

/// The endpoints the gateway forwards, as apps address them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Route {
    Models,
    Chat,
    Voices,
    Speech,
    Transcriptions,
}

impl Route {
    fn of(path: &str) -> Option<Route> {
        Some(match path {
            "/v1/models" => Route::Models,
            "/v1/chat/completions" => Route::Chat,
            "/v1/audio/voices" => Route::Voices,
            "/v1/audio/speech" => Route::Speech,
            "/v1/audio/transcriptions" => Route::Transcriptions,
            _ => return None,
        })
    }

    fn method(self) -> Method {
        match self {
            Route::Models | Route::Voices => Method::GET,
            Route::Chat | Route::Speech | Route::Transcriptions => Method::POST,
        }
    }
}

/// Runs the gateway until SIGTERM or Ctrl-C.
pub fn serve(config: Config) -> Result<(), String> {
    install_tls();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| format!("cannot start: {e}"))?;
    runtime.block_on(async move {
        let listener = TcpListener::bind(&config.host).await.map_err(|e| format!("cannot listen on {}: {e}", config.host))?;
        let gateway = Arc::new(Gateway::new(config)?);
        run(listener, gateway, stopped()).await;
        Ok(())
    })
}

/// TLS through ring, which builds in the build VM with no CMake, unlike
/// aws-lc. rustls deprecates it only for lacking post-quantum key exchange.
#[allow(deprecated)]
pub fn install_tls() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// Resolves on SIGTERM, as systemd stops the unit, or Ctrl-C.
async fn stopped() {
    #[cfg(unix)]
    {
        let Ok(mut term) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) else {
            let _ = tokio::signal::ctrl_c().await;
            return;
        };
        tokio::select! {
            _ = term.recv() => {}
            _ = tokio::signal::ctrl_c() => {}
        }
    }
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
}

/// Serves connections from `listener` until `shutdown`, then lets running
/// requests finish for [`SHUTDOWN_GRACE`].
pub async fn run(listener: TcpListener, gateway: Arc<Gateway>, shutdown: impl Future<Output = ()>) {
    let graceful = GracefulShutdown::new();
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let Ok((stream, _)) = accepted else {
                    // Out of file descriptors, say: wait, rather than spin.
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                };
                let gateway = gateway.clone();
                let service = service_fn(move |request| {
                    let gateway = gateway.clone();
                    async move { Ok::<_, Infallible>(gateway.handle(request).await) }
                });
                let connection = graceful.watch(http1::Builder::new().serve_connection(TokioIo::new(stream), service));
                tokio::spawn(async move {
                    let _ = connection.await;
                });
            }
            () = &mut shutdown => break,
        }
    }
    drop(listener);
    tokio::select! {
        () = graceful.shutdown() => {}
        () = tokio::time::sleep(SHUTDOWN_GRACE) => {}
    }
}

/// The gateway's state: its settings, the client for the site and the calls running.
pub struct Gateway {
    config: Config,
    store: Store,
    profile: PathBuf,
    client: reqwest::Client,
    calls: Arc<Semaphore>,
    site: Mutex<Option<(String, Instant)>>,
}

impl Gateway {
    pub fn new(config: Config) -> Result<Gateway, String> {
        let library = Library::new(config.prefix.clone());
        let client = reqwest::Client::builder()
            // Credentials go to the official site alone: never follow it elsewhere.
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .connect_timeout(config.connect_timeout)
            .read_timeout(config.read_timeout)
            .user_agent(crate::http::user_agent())
            .build()
            .map_err(|e| format!("cannot make the HTTP client: {e}"))?;
        Ok(Gateway {
            store: Store::new(&library),
            profile: library.profile().to_path_buf(),
            calls: Arc::new(Semaphore::new(config.max_calls.max(1))),
            config,
            client,
            site: Mutex::new(None),
        })
    }

    /// The official site's origin, looked up at most once a minute: the
    /// lookup may detect the region, which takes a while.
    async fn site(&self) -> String {
        if let Some(site) = &self.config.upstream {
            return site.clone();
        }
        let mut cached = self.site.lock().await;
        if let Some((site, at)) = cached.as_ref() {
            if at.elapsed() < SITE_TTL {
                return site.clone();
            }
        }
        let prefix = self.config.prefix.clone();
        let site = tokio::task::spawn_blocking(move || crate::sites::current(&prefix).origin())
            .await
            .unwrap_or_else(|_| format!("https://{}", crate::sites::DEFAULT_HOST));
        *cached = Some((site.clone(), Instant::now()));
        site
    }

    /// Answers one request from an app.
    pub async fn handle(&self, request: Request<Incoming>) -> Response<Body> {
        let host = request.headers().get(header::HOST).and_then(|v| v.to_str().ok());
        if host != Some(self.config.host.as_str()) {
            return self.fail(StatusCode::FORBIDDEN, "forbidden_host", "", 0);
        }
        // A web page can still address loopback directly, and a multipart
        // upload needs no CORS preflight: browsers name the page in `Origin`
        // and `Sec-Fetch-Site`, apps' HTTP clients do not.
        let site_header = request.headers().get("sec-fetch-site").and_then(|v| v.to_str().ok());
        if request.headers().contains_key(header::ORIGIN) || site_header.is_some_and(|s| s != "none") {
            return self.fail(StatusCode::FORBIDDEN, "forbidden_origin", "", 0);
        }
        let Some(route) = Route::of(request.uri().path()) else {
            return self.fail(StatusCode::NOT_FOUND, "not_found", "", 0);
        };
        if request.method() != route.method() {
            return self.fail(StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed", "", 0);
        }
        if let Err(refused) = self.allowed() {
            return refused;
        }
        let limit = if route == Route::Transcriptions { self.config.upload_limit } else { self.config.json_limit };
        let length = request.headers().get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()?.parse::<u64>().ok());
        if length.is_some_and(|n| n > limit) {
            return self.fail(StatusCode::PAYLOAD_TOO_LARGE, "request_too_large", "", 0);
        }

        let site = self.site().await;
        let Ok(permit) = self.calls.clone().acquire_owned().await else {
            return self.fail(StatusCode::SERVICE_UNAVAILABLE, "offline", &site, 0);
        };
        // Asked again once its turn comes: AI may have been turned off, or
        // the handheld signed out, while it waited behind other calls.
        let token = match self.allowed() {
            Ok(token) => token,
            Err(refused) => return refused,
        };
        let path = &request.uri().path()["/v1".len()..];
        let query = request.uri().query().map(|q| format!("?{q}")).unwrap_or_default();
        let logical_url = format!("{site}/api/v1{path}{query}");
        let device_id = self.store.device_id().ok();
        let req_headers: Vec<(header::HeaderName, HeaderValue)> = [header::CONTENT_TYPE, header::ACCEPT, header::CONTENT_LENGTH]
            .into_iter()
            .filter_map(|name| request.headers().get(&name).cloned().map(|value| (name, value)))
            .collect();
        let can_buffer_for_fallback = route.method() == Method::GET
            || (route != Route::Transcriptions && length.is_some_and(|n| n <= 1_048_576));
        let mut ip_candidate = if can_buffer_for_fallback {
            crate::mirror_ip::candidate_ip_url(&logical_url, None)
        } else {
            None
        };
        let too_large = Arc::new(AtomicBool::new(false));
        let (buffered_body, streaming_body) = if route.method() == Method::POST {
            if ip_candidate.is_some() && can_buffer_for_fallback {
                let collected = limited(request.into_body(), limit, too_large.clone()).collect().await;
                match collected {
                    Ok(bytes) => (Some(bytes.to_bytes()), None),
                    Err(_) if too_large.load(Ordering::Relaxed) => {
                        return self.fail(StatusCode::PAYLOAD_TOO_LARGE, "request_too_large", "", 0);
                    }
                    Err(error) => {
                        eprintln!("gizlet-ai: failed to read request body: {error}");
                        return self.fail(StatusCode::BAD_GATEWAY, "upstream_error", &site, 0);
                    }
                }
            } else {
                (None, Some(limited(request.into_body(), limit, too_large.clone())))
            }
        } else {
            (None, None)
        };

        let mut streaming_body = streaming_body;
        let response = loop {
            let target_url = ip_candidate
                .as_ref()
                .map_or(logical_url.as_str(), |candidate| candidate.url.as_str());
            let mut upstream = self.client.request(route.method(), target_url).bearer_auth(&token);
            if let Some(id) = &device_id {
                upstream = upstream.header("x-gizlet-device", id);
            }
            for (name, value) in &req_headers {
                upstream = upstream.header(name, value.clone());
            }
            if let Some(bytes) = &buffered_body {
                upstream = upstream.body(bytes.clone());
            } else if let Some(body) = streaming_body.take() {
                upstream = upstream.body(body);
            }

            match tokio::time::timeout(self.config.response_timeout, upstream.send()).await {
                Ok(Ok(response))
                    if ip_candidate.is_some() && crate::mirror_ip::should_fallback_status(response.status().as_u16()) =>
                {
                    if let Some(candidate) = ip_candidate.take() {
                        crate::mirror_ip::record_fallback(&candidate.logical_host);
                    }
                    continue;
                }
                Ok(Ok(response)) => break response,
                Ok(Err(_)) if too_large.load(Ordering::Relaxed) => {
                    return self.fail(StatusCode::PAYLOAD_TOO_LARGE, "request_too_large", "", 0);
                }
                Ok(Err(_)) if ip_candidate.is_some() => {
                    if let Some(candidate) = ip_candidate.take() {
                        crate::mirror_ip::record_fallback(&candidate.logical_host);
                    }
                    continue;
                }
                Ok(Err(error)) if error.is_connect() || error.is_timeout() => {
                    eprintln!("gizlet-ai: {site} unreachable: {error}");
                    return self.fail(StatusCode::SERVICE_UNAVAILABLE, "offline", &site, 0);
                }
                Ok(Err(error)) => {
                    eprintln!("gizlet-ai: request to {site} failed: {error}");
                    return self.fail(StatusCode::BAD_GATEWAY, "upstream_error", &site, 0);
                }
                Err(_) if ip_candidate.is_some() => {
                    if let Some(candidate) = ip_candidate.take() {
                        crate::mirror_ip::record_fallback(&candidate.logical_host);
                    }
                    continue;
                }
                Err(_) => {
                    eprintln!("gizlet-ai: {site} did not answer within {:?}", self.config.response_timeout);
                    return self.fail(StatusCode::BAD_GATEWAY, "upstream_error", &site, 504);
                }
            }
        };
        if response.status().is_success() {
            return pass_through(response, permit);
        }
        drop(permit);
        self.site_error(response, &site).await
    }

    /// The session to send, if apps may use AI now and the handheld is signed in.
    fn allowed(&self) -> Result<String, Response<Body>> {
        if !AiSettings::load(&self.config.prefix).enabled {
            return Err(self.fail(StatusCode::FORBIDDEN, "ai_disabled", "", 0));
        }
        self.store.session_token().ok_or_else(|| self.fail(StatusCode::UNAUTHORIZED, "account_required", "", 0))
    }

    /// An answer from the site that is not a success, as the app gets it.
    async fn site_error(&self, response: reqwest::Response, site: &str) -> Response<Body> {
        let status = response.status();
        let content_type = response.headers().get(header::CONTENT_TYPE).cloned();
        let body = read_some(response, ERROR_LIMIT).await;
        let code = serde_json::from_slice::<serde_json::Value>(&body)
            .ok()
            .and_then(|v| v.pointer("/error/code").and_then(|c| c.as_str()).map(str::to_string));
        match status.as_u16() {
            401 => self.fail(StatusCode::UNAUTHORIZED, "account_expired", site, 401),
            403 if code.as_deref() == Some("openrouter_unlinked") => self.fail(StatusCode::FORBIDDEN, "openrouter_unlinked", site, 403),
            402 => self.fail(StatusCode::PAYMENT_REQUIRED, "insufficient_credits", site, 402),
            429 => self.fail(StatusCode::TOO_MANY_REQUESTS, "rate_limited", site, 429),
            // The app's own mistakes (an unknown model, a missing field): as the site said them.
            400..=499 => {
                let mut out = Response::builder().status(status).header(header::CACHE_CONTROL, "no-store");
                if let Some(content_type) = content_type {
                    out = out.header(header::CONTENT_TYPE, content_type);
                }
                out.body(full(body)).unwrap_or_else(|_| self.fail(StatusCode::BAD_GATEWAY, "upstream_error", site, status.as_u16()))
            }
            other => {
                eprintln!("gizlet-ai: {site} answered {other}");
                self.fail(StatusCode::BAD_GATEWAY, "upstream_error", site, other)
            }
        }
    }

    /// An error in OpenAI's format, in the current profile's language.
    fn fail(&self, status: StatusCode, code: &str, site: &str, upstream: u16) -> Response<Body> {
        let text = message(code, message_language_in(&self.config.prefix, &self.profile), site, upstream);
        let body = serde_json::json!({ "error": { "type": code, "code": code, "message": text } });
        let mut response = Response::new(full(Bytes::from(body.to_string())));
        *response.status_mut() = status;
        let headers = response.headers_mut();
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        response
    }
}

fn full(bytes: Bytes) -> Body {
    Full::new(bytes).map_err(|never| match never {}).boxed_unsync()
}

/// The app's request body as it arrives, failing once it passes `limit` bytes.
fn limited(body: Incoming, limit: u64, too_large: Arc<AtomicBool>) -> reqwest::Body {
    let mut seen = 0u64;
    let stream = BodyStream::new(body).filter_map(move |frame| {
        let item = match frame {
            Ok(frame) => frame.into_data().ok().map(|data| {
                seen += data.len() as u64;
                if seen > limit {
                    too_large.store(true, Ordering::Relaxed);
                    Err(Error::from("the request is too large"))
                } else {
                    Ok(data)
                }
            }),
            Err(error) => Some(Err(Error::from(error))),
        };
        std::future::ready(item)
    });
    reqwest::Body::wrap_stream(stream)
}

/// The site's successful answer, streamed to the app as it arrives. The
/// call keeps its place among the running ones until the stream ends.
fn pass_through(response: reqwest::Response, permit: OwnedSemaphorePermit) -> Response<Body> {
    let mut out = Response::builder().status(response.status()).header(header::CACHE_CONTROL, "no-store");
    for name in [header::CONTENT_TYPE, header::CONTENT_DISPOSITION] {
        if let Some(value) = response.headers().get(&name) {
            out = out.header(name, value.clone());
        }
    }
    let stream = response.bytes_stream().map(move |chunk| {
        let _running = &permit;
        chunk.map(Frame::data).map_err(Error::from)
    });
    out.body(StreamBody::new(stream).boxed_unsync()).unwrap_or_else(|_| Response::new(full(Bytes::new())))
}

/// Up to `limit` bytes of a response body.
async fn read_some(response: reqwest::Response, limit: usize) -> Bytes {
    let mut body = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(Ok(chunk)) = stream.next().await {
        body.extend_from_slice(&chunk[..chunk.len().min(limit - body.len())]);
        if body.len() == limit {
            break;
        }
    }
    Bytes::from(body)
}

#[cfg(test)]
mod tests;
