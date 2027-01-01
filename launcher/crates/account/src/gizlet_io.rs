//! Requests to gizlet.io's API, which the Store and the device's account make with one client.
//!
//! A thread of its own runs them all with reqwest: over HTTPS (plain HTTP only when `GIZLET_MIRROR`
//! names such a site), with at most three redirects, and none for a request that carries the
//! device's credentials. Requests without credentials may go to a mirror's address directly
//! ([`gizlet_base::mirror_ip`]).

use gizlet_base::network::BootInstant;
use gizlet_base::sites;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

pub const JSON_LIMIT: u64 = 4 * 1024 * 1024;

const MAX_REDIRECTS: usize = 3;

/// Why a request failed, or what the Store meant to do with its answer. One type for both: the
/// Store's worker passes it to the Launcher as JSON.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub enum Error {
    Cancelled,
    /// No network, or the server could not be reached.
    Offline,
    /// The API answered with an error: its code and message.
    Api { status: u16, code: String, message: String },
    /// The app is installed from another repository or as a file, so the Store does not follow a channel for it.
    OtherSource { id: String, from: Option<String> },
    /// A single-DLC download failed because the installed base package is outdated and its old DLC pack is gone.
    UpdateGameRequired { id: String, asset: String },
    /// Unpacking a dropped `.gzl` requires missing runtime(s) that could not be fetched while offline.
    MissingRuntimeOffline { runtimes: Vec<String>, detail: String },
    Other(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Cancelled => f.write_str("download cancelled"),
            Error::Offline => f.write_str("cannot reach gizlet.io; check the network"),
            Error::Api { message, .. } => f.write_str(message),
            Error::OtherSource { id, from: Some(repo) } => write!(f, "{id} is installed from {repo}"),
            Error::OtherSource { id, from: None } => write!(f, "{id} is installed from a file"),
            Error::UpdateGameRequired { id, asset } => {
                write!(f, "update {id} first before downloading asset '{asset}' (its old asset pack is no longer available)")
            }
            Error::MissingRuntimeOffline { runtimes, detail } => {
                write!(f, "missing required runtime(s) ({}): {detail}", runtimes.join(", "))
            }
            Error::Other(message) => f.write_str(message),
        }
    }
}

impl Error {
    /// The API's error code, when it answered with one.
    pub fn code(&self) -> Option<&str> {
        match self {
            Error::Api { code, .. } => Some(code),
            _ => None,
        }
    }
}

pub fn other(e: impl std::fmt::Display) -> Error {
    Error::Other(e.to_string())
}

struct HttpSpec {
    method: reqwest::Method,
    url: String,
    accept: Option<&'static str>,
    headers: Vec<(String, String)>,
    body: Option<String>,
    limit: u64,
    timeout: Duration,
    follow_redirects: bool,
}

type HttpFullResult = Result<(u16, Vec<u8>, Option<String>), Error>;

type HttpBatchResult = Vec<Result<(u16, Vec<u8>), Error>>;

enum HttpMsg {
    One {
        spec: HttpSpec,
        reply: std::sync::mpsc::Sender<HttpFullResult>,
    },
    Batch {
        specs: Vec<HttpSpec>,
        reply: std::sync::mpsc::Sender<HttpBatchResult>,
    },
}

/// Whether loopback DNS answers should be allowed for the Store/account HTTP client.
///
/// Only enabled when the operator or test harness explicitly overrides the site (`GIZLET_MIRROR`)
/// or installs a custom root CA (`SSL_CERT_FILE`, e.g., offline QEMU integration tests binding
/// `gizlet.io` / `mirror.test` to `127.0.0.1` in `/etc/hosts`). Production handhelds never set
/// either variable, so [`gizlet_base::http::PublicDnsResolver`] stays active and blocks rogue
/// hotspot DNS answers pointing at `127.0.0.1`.
fn allow_loopback_dns_with(has_mirror_override: bool, ssl_cert_file: Option<&std::ffi::OsStr>) -> bool {
    has_mirror_override || ssl_cert_file.is_some_and(|v| !v.is_empty())
}

fn build_store_default_client() -> Result<reqwest::Client, reqwest::Error> {
    let mut builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .pool_idle_timeout(gizlet_base::mirror_ip::POOL_IDLE_TIMEOUT)
        .pool_max_idle_per_host(6)
        .user_agent(gizlet_base::http::user_agent());
    let ssl_cert_file = std::env::var_os("SSL_CERT_FILE");
    if !allow_loopback_dns_with(sites::env_override().is_some(), ssl_cert_file.as_deref()) {
        builder = builder.dns_resolver(Arc::new(gizlet_base::http::PublicDnsResolver));
    }
    builder.build()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CanonicalFallbackEntry {
    epoch: u64,
    until: BootInstant,
}

static CANONICAL_FALLBACK: OnceLock<Mutex<HashMap<String, CanonicalFallbackEntry>>> = OnceLock::new();

fn canonical_fallback_cache() -> &'static Mutex<HashMap<String, CanonicalFallbackEntry>> {
    CANONICAL_FALLBACK.get_or_init(|| Mutex::new(HashMap::new()))
}

fn is_canonical_fallen_back_at(host: &str, epoch: u64, now: BootInstant) -> bool {
    let key = host.to_ascii_lowercase();
    let Ok(mut map) = canonical_fallback_cache().lock() else {
        return false;
    };
    if let Some(&entry) = map.get(&key) {
        if entry.epoch == epoch && now < entry.until {
            return true;
        }
        map.remove(&key);
    }
    false
}

fn record_canonical_fallback_at(host: &str, epoch: u64, now: BootInstant) {
    let key = host.to_ascii_lowercase();
    if let Ok(mut map) = canonical_fallback_cache().lock() {
        map.insert(
            key,
            CanonicalFallbackEntry {
                epoch,
                until: now + gizlet_base::mirror_ip::FALLBACK_TTL,
            },
        );
    }
}

fn clear_canonical_fallback(host: &str) {
    let key = host.to_ascii_lowercase();
    if let Ok(mut map) = canonical_fallback_cache().lock() {
        map.remove(&key);
    }
}

fn resolve_control_plane_origins(
    primary: &str,
    host: &str,
    canonical_fallback: Option<&str>,
    epoch: u64,
    now: BootInstant,
) -> (String, Option<String>) {
    let Some(canonical) = canonical_fallback else {
        return (primary.to_string(), None);
    };
    if is_canonical_fallen_back_at(host, epoch, now) {
        (canonical.to_string(), Some(primary.to_string()))
    } else {
        (primary.to_string(), Some(canonical.to_string()))
    }
}

/// Resolves `(api_base, fallback_api_base)` for a control-plane IPC client such as `gizlet-lan`.
///
/// When Launcher has already failed over this official mirror to `https://gizlet.io` within the
/// current network epoch, hands the working canonical origin directly as `api_base` (keeping the
/// mirror as `fallback_api_base`) so both legacy daemons (`<= v0.3.1`, which ignore
/// `fallback_api_base`) and `v0.3.2+` connect immediately without hitting the broken mirror first.
pub fn control_plane_origins(site: &sites::OfficialSite) -> (String, Option<String>) {
    let primary = site.origin();
    resolve_control_plane_origins(
        &primary,
        site.host(),
        site.canonical_fallback(),
        gizlet_base::network::epoch(),
        BootInstant::now(),
    )
}

/// Returns `(mirror_host, https://gizlet.io/...)` when `url` targets an official mirror
/// (such as `gizlet.cc`) over default-port HTTPS with no `GIZLET_MIRROR` override active.
fn canonical_fallback_url(url: &reqwest::Url) -> Option<(String, reqwest::Url)> {
    if sites::env_override().is_some() {
        return None;
    }
    if url.scheme() != "https"
        || url.port().is_some_and(|port| port != 443)
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    let host = url.host_str()?.to_ascii_lowercase();
    if !gizlet_base::mirror_ip::is_official_mirror_host(&host, None) {
        return None;
    }
    let mut canonical = url.clone();
    canonical.set_host(Some(sites::DEFAULT_HOST)).ok()?;
    let _ = canonical.set_port(None);
    Some((host, canonical))
}

fn is_idempotent_method(method: &reqwest::Method) -> bool {
    matches!(
        *method,
        reqwest::Method::GET
            | reqwest::Method::HEAD
            | reqwest::Method::PUT
            | reqwest::Method::DELETE
    )
}

fn is_canonical_retry_safe(method: &reqwest::Method, err: &reqwest::Error) -> bool {
    // `err.is_connect()` already covers DNS resolution failures (including `PublicDnsResolver`
    // loopback rejections), TCP connect failures, and TLS handshake errors before any bytes are sent.
    is_idempotent_method(method) || err.is_connect()
}

/// Reserves half of the request budget (capped at 10 s, floored at 2 s when the budget
/// allows) so a stalled first attempt still leaves time to clear sticky fallback state
/// and retry the alternate origin inside `job.timeout`.
fn fallback_attempt_timeout(job_timeout: Duration) -> Duration {
    let half = job_timeout / 2;
    if half >= Duration::from_secs(2) {
        half.min(Duration::from_secs(10))
    } else {
        half.max(Duration::from_millis(100)).min(job_timeout)
    }
}

async fn try_sticky_canonical(
    req: reqwest::RequestBuilder,
    method: &reqwest::Method,
    mirror_host: &str,
    attempt_timeout: Duration,
) -> Result<Option<reqwest::Response>, Error> {
    match tokio::time::timeout(attempt_timeout, req.send()).await {
        Ok(Ok(resp))
            if !(is_idempotent_method(method) && matches!(resp.status().as_u16(), 502..=504)) =>
        {
            Ok(Some(resp))
        }
        Ok(Ok(_)) => {
            clear_canonical_fallback(mirror_host);
            Ok(None)
        }
        Ok(Err(err)) => {
            clear_canonical_fallback(mirror_host);
            if is_canonical_retry_safe(method, &err) {
                Ok(None)
            } else {
                Err(map_reqwest_error(err))
            }
        }
        Err(_elapsed) => {
            clear_canonical_fallback(mirror_host);
            if is_idempotent_method(method) {
                Ok(None)
            } else {
                Err(Error::Offline)
            }
        }
    }
}

fn rewrite_header_for_canonical<'a>(
    name: &str,
    value: &'a str,
    mirror_host: Option<&str>,
) -> std::borrow::Cow<'a, str> {
    if let Some(host) = mirror_host {
        if name.eq_ignore_ascii_case("origin")
            && value.eq_ignore_ascii_case(&format!("https://{host}"))
        {
            return std::borrow::Cow::Borrowed(sites::CANONICAL);
        }
    }
    std::borrow::Cow::Borrowed(value)
}

#[allow(clippy::too_many_arguments)]
fn build_http_request(
    client: &reqwest::Client,
    method: reqwest::Method,
    target_url: reqwest::Url,
    job: &HttpSpec,
    has_accept_enc: bool,
    same_origin: bool,
    body: Option<&String>,
    canonical_from_mirror: Option<&str>,
) -> reqwest::RequestBuilder {
    let mut req = client.request(method, target_url);
    if let Some(accept) = job.accept {
        req = req.header(reqwest::header::ACCEPT, accept);
    }
    if !has_accept_enc && job.accept == Some("application/json") {
        req = req.header(reqwest::header::ACCEPT_ENCODING, "gzip");
    }
    for (name, value) in &job.headers {
        if !same_origin
            && (name.eq_ignore_ascii_case("x-gizlet-device")
                || name.eq_ignore_ascii_case("authorization"))
        {
            continue;
        }
        let rewritten = rewrite_header_for_canonical(name, value, canonical_from_mirror);
        req = req.header(name.as_str(), rewritten.as_ref());
    }
    if let Some(payload) = body {
        req = req
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(payload.clone());
    }
    req
}

struct StoreHttpPool {
    epoch: u64,
    default: reqwest::Client,
    dual_san: std::collections::HashMap<String, reqwest::Client>,
}

impl StoreHttpPool {
    fn new() -> Result<Self, reqwest::Error> {
        Ok(Self {
            epoch: gizlet_base::network::epoch(),
            default: build_store_default_client()?,
            dual_san: std::collections::HashMap::new(),
        })
    }

    fn sync_epoch(&mut self, refresh: bool) -> u64 {
        let current = if refresh {
            gizlet_base::network::refresh_epoch()
        } else {
            gizlet_base::network::epoch()
        };
        if current != self.epoch {
            if let Ok(fresh) = build_store_default_client() {
                self.default = fresh;
            }
            self.dual_san.clear();
            self.epoch = current;
        }
        self.epoch
    }

    fn default_client(&mut self, refresh: bool) -> (u64, reqwest::Client) {
        let epoch = self.sync_epoch(refresh);
        (epoch, self.default.clone())
    }

    fn dual_san_client(&mut self, logical_host: &str) -> Option<reqwest::Client> {
        self.sync_epoch(false);
        let key = logical_host.to_ascii_lowercase();
        if let Some(client) = self.dual_san.get(&key) {
            return Some(client.clone());
        }
        let client = gizlet_base::mirror_ip::build_dual_san_client(&key, gizlet_base::mirror_ip::ClientProfile::Store)?;
        self.dual_san.insert(key, client.clone());
        Some(client)
    }
}

struct StoreHttp {
    tx: tokio::sync::mpsc::UnboundedSender<HttpMsg>,
}

static STORE_HTTP: OnceLock<Result<StoreHttp, String>> = OnceLock::new();

fn store_http() -> Result<&'static StoreHttp, Error> {
    STORE_HTTP
        .get_or_init(|| {
            gizlet_base::http::install_tls();
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<HttpMsg>();
            let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
            std::thread::Builder::new()
                .name("store-http".into())
                .spawn(move || {
                    let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                        Ok(rt) => rt,
                        Err(e) => {
                            let _ = ready_tx.send(Err(format!("cannot start store HTTP runtime: {e}")));
                            return;
                        }
                    };
                    let pool = match StoreHttpPool::new() {
                        Ok(p) => Arc::new(std::sync::Mutex::new(p)),
                        Err(e) => {
                            let _ = ready_tx.send(Err(format!("cannot build store HTTP client: {e}")));
                            return;
                        }
                    };
                    let _ = ready_tx.send(Ok(()));
                    runtime.block_on(async move {
                        while let Some(msg) = rx.recv().await {
                            let pool = Arc::clone(&pool);
                            match msg {
                                HttpMsg::One { spec, reply } => {
                                    tokio::spawn(async move {
                                        let res = run_http_job(pool, &spec).await;
                                        let _ = reply.send(res);
                                    });
                                }
                                HttpMsg::Batch { specs, reply } => {
                                    tokio::spawn(async move {
                                        let futs = specs.iter().map(|spec| async {
                                            run_http_job(Arc::clone(&pool), spec)
                                                .await
                                                .map(|(status, body, _etag)| (status, body))
                                        });
                                        let results = futures_util::future::join_all(futs).await;
                                        let _ = reply.send(results);
                                    });
                                }
                            }
                        }
                    });
                })
                .map_err(|e| format!("cannot spawn store HTTP thread: {e}"))?;
            ready_rx
                .recv()
                .map_err(|_| "store HTTP worker exited early".to_string())??;
            Ok(StoreHttp { tx })
        })
        .as_ref()
        .map_err(|e| Error::Other(e.clone()))
}

fn check_http_scheme(url: &reqwest::Url, allow_http: bool) -> Result<(), Error> {
    match url.scheme() {
        "https" => Ok(()),
        "http" if allow_http => Ok(()),
        other => Err(Error::Other(format!("unsupported protocol {other}"))),
    }
}

fn map_reqwest_error(e: reqwest::Error) -> Error {
    if e.is_timeout() || e.is_connect() || e.is_request() || e.is_body() {
        Error::Offline
    } else {
        Error::Other(format!("request failed: {e}"))
    }
}

fn decode_gzip_limited(bytes: &[u8], limit: u64) -> Result<Vec<u8>, Error> {
    use std::io::Read as _;
    let mut decoder = flate2::read::GzDecoder::new(bytes);
    let mut out = Vec::new();
    decoder
        .by_ref()
        .take(limit.saturating_add(1))
        .read_to_end(&mut out)
        .map_err(|e| Error::Other(format!("gzip decode: {e}")))?;
    if out.len() as u64 > limit {
        return Err(Error::Other("response exceeds size limit".into()));
    }
    Ok(out)
}

async fn run_http_job(
    pool: Arc<std::sync::Mutex<StoreHttpPool>>,
    job: &HttpSpec,
) -> Result<(u16, Vec<u8>, Option<String>), Error> {
    let allow_http = sites::allow_plain_http(&job.url);
    let mut current = reqwest::Url::parse(&job.url).map_err(|e| Error::Other(format!("invalid URL: {e}")))?;
    check_http_scheme(&current, allow_http)?;
    let initial_origin = current.origin();
    let mut same_origin = true;
    let mut method = job.method.clone();
    let mut body = job.body.clone();
    let max_hops = if job.follow_redirects { MAX_REDIRECTS } else { 0 };

    let fut = async {
        let has_auth = job
            .headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("authorization"));
        let mut redirect_fallback: Option<(String, Option<u16>)> = None;
        for hop in 0..=max_hops {
            let (mut req_epoch, mut default_client) =
                pool.lock().unwrap_or_else(|e| e.into_inner()).default_client(false);
            let canonical_alt = canonical_fallback_url(&current);
            let has_accept_enc = job
                .headers
                .iter()
                .any(|(n, _)| n.eq_ignore_ascii_case("accept-encoding"));
            let mut sticky_response = None;
            let mut tried_canonical = false;
            if let Some((mirror_host, canonical_url)) = &canonical_alt {
                if is_canonical_fallen_back_at(mirror_host, req_epoch, BootInstant::now()) {
                    tried_canonical = true;
                    let req = build_http_request(
                        &default_client,
                        method.clone(),
                        canonical_url.clone(),
                        job,
                        has_accept_enc,
                        same_origin,
                        body.as_ref(),
                        Some(mirror_host.as_str()),
                    );
                    if let Some(resp) = try_sticky_canonical(
                        req,
                        &method,
                        mirror_host,
                        fallback_attempt_timeout(job.timeout),
                    )
                    .await?
                    {
                        current = canonical_url.clone();
                        sticky_response = Some(resp);
                    }
                }
            }
            let (mut response, mut used_ip_candidate) = if let Some(resp) = sticky_response {
                (resp, None)
            } else {
                let mut ip_candidate = if redirect_fallback.is_none()
                    && job.timeout > Duration::from_secs(2)
                    && gizlet_base::mirror_ip::is_safe_unauthenticated(method.as_str(), has_auth)
                {
                    gizlet_base::mirror_ip::candidate_ip_url_async(current.as_str(), None).await
                } else {
                    None
                };
                let ip_send_timeout = (job.timeout / 2).clamp(Duration::from_secs(2), Duration::from_secs(10));
                let mut pending_fallback: Option<(String, Option<u16>)> = redirect_fallback.take();
                let mut epoch_retried = false;
                loop {
                    let (active_client, target_url) = if let Some(candidate) = &ip_candidate {
                        let dual = pool
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .dual_san_client(&candidate.logical_host);
                        if let (Some(dual_client), Ok(ip_url)) = (dual, reqwest::Url::parse(&candidate.url)) {
                            (dual_client, ip_url)
                        } else {
                            ip_candidate = None;
                            (default_client.clone(), current.clone())
                        }
                    } else {
                        (default_client.clone(), current.clone())
                    };
                    let req = build_http_request(
                        &active_client,
                        method.clone(),
                        target_url,
                        job,
                        has_accept_enc,
                        same_origin,
                        body.as_ref(),
                        None,
                    );
                    let sent = if ip_candidate.is_some() {
                        match tokio::time::timeout(ip_send_timeout, req.send()).await {
                            Ok(res) => res,
                            Err(_elapsed) => {
                                if let Some(candidate) = ip_candidate.take() {
                                    pending_fallback = Some((candidate.logical_host, None));
                                }
                                continue;
                            }
                        }
                    } else {
                        req.send().await
                    };
                    match sent {
                        Ok(resp) if ip_candidate.is_some() && gizlet_base::mirror_ip::should_fallback_status(resp.status().as_u16()) => {
                            let status_code = resp.status().as_u16();
                            if let Some(candidate) = ip_candidate.take() {
                                pending_fallback = Some((candidate.logical_host, Some(status_code)));
                            }
                            continue;
                        }
                        Ok(resp) => {
                            if ip_candidate.is_none() {
                                if let Some((host, ip_status)) = pending_fallback.take() {
                                    gizlet_base::mirror_ip::confirm_fallback(&host, ip_status, resp.status().as_u16());
                                }
                                if !tried_canonical
                                    && is_idempotent_method(&method)
                                    && matches!(resp.status().as_u16(), 502..=504)
                                {
                                    if let Some((mirror_host, canonical_url)) = &canonical_alt {
                                        let fb_req = build_http_request(
                                            &default_client,
                                            method.clone(),
                                            canonical_url.clone(),
                                            job,
                                            has_accept_enc,
                                            same_origin,
                                            body.as_ref(),
                                            Some(mirror_host.as_str()),
                                        );
                                        if let Ok(fb_resp) = fb_req.send().await {
                                            if fb_resp.status().as_u16() < 500 {
                                                record_canonical_fallback_at(
                                                    mirror_host,
                                                    req_epoch,
                                                    BootInstant::now(),
                                                );
                                            }
                                            current = canonical_url.clone();
                                            break (fb_resp, None);
                                        }
                                    }
                                }
                            }
                            break (resp, ip_candidate);
                        }
                        Err(_err) if ip_candidate.is_some() => {
                            if let Some(candidate) = ip_candidate.take() {
                                pending_fallback = Some((candidate.logical_host, None));
                            }
                            continue;
                        }
                        Err(err) => {
                            if !epoch_retried
                                && matches!(method, reqwest::Method::GET | reqwest::Method::HEAD)
                            {
                                let (next_epoch, fresh_client) =
                                    pool.lock().unwrap_or_else(|e| e.into_inner()).default_client(true);
                                if next_epoch != req_epoch {
                                    epoch_retried = true;
                                    req_epoch = next_epoch;
                                    default_client = fresh_client;
                                    continue;
                                }
                            }
                            if !tried_canonical && is_canonical_retry_safe(&method, &err) {
                                if let Some((mirror_host, canonical_url)) = &canonical_alt {
                                    let fb_req = build_http_request(
                                        &default_client,
                                        method.clone(),
                                        canonical_url.clone(),
                                        job,
                                        has_accept_enc,
                                        same_origin,
                                        body.as_ref(),
                                        Some(mirror_host.as_str()),
                                    );
                                    match fb_req.send().await {
                                        Ok(fb_resp) => {
                                            if fb_resp.status().as_u16() < 500 {
                                                record_canonical_fallback_at(
                                                    mirror_host,
                                                    req_epoch,
                                                    BootInstant::now(),
                                                );
                                            }
                                            current = canonical_url.clone();
                                            break (fb_resp, None);
                                        }
                                        Err(fb_err) => return Err(map_reqwest_error(fb_err)),
                                    }
                                }
                            }
                            return Err(map_reqwest_error(err));
                        }
                    }
                }
            };
            let active_origin = current.origin();
            let status = response.status();
            if status.is_redirection() {
                if !job.follow_redirects {
                    return Err(Error::Other("refused redirect on credentialed request".into()));
                }
                if let Some(location) = response
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|v| v.to_str().ok())
                {
                    if hop == max_hops {
                        return Err(Error::Other("too many redirects".into()));
                    }
                    let next = current.join(location).map_err(|e| Error::Other(format!("bad redirect: {e}")))?;
                    check_http_scheme(&next, sites::allow_plain_http(next.as_str()))?;
                    if let Some(candidate) = used_ip_candidate.take() {
                        if next.origin() == current.origin() {
                            redirect_fallback = Some((candidate.logical_host, Some(status.as_u16())));
                        }
                    }
                    if matches!(status.as_u16(), 301..=303) && method == reqwest::Method::POST {
                        method = reqwest::Method::GET;
                        body = None;
                    }
                    current = next;
                    same_origin = same_origin && (current.origin() == initial_origin || current.origin() == active_origin);
                    continue;
                }
            }
            let etag = response
                .headers()
                .get(reqwest::header::ETAG)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            let is_gzip = response
                .headers()
                .get_all(reqwest::header::CONTENT_ENCODING)
                .iter()
                .filter_map(|v| v.to_str().ok())
                .flat_map(|s| s.split(','))
                .any(|tok| tok.trim().eq_ignore_ascii_case("gzip"));
            if response.content_length().is_some_and(|len| len > job.limit) {
                return Err(Error::Other("response exceeds size limit".into()));
            }
            let mut out = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(map_reqwest_error)? {
                if (out.len() as u64).saturating_add(chunk.len() as u64) > job.limit {
                    return Err(Error::Other("response exceeds size limit".into()));
                }
                out.extend_from_slice(&chunk);
            }
            if is_gzip && !out.is_empty() {
                out = decode_gzip_limited(&out, job.limit)?;
            }
            return Ok((status.as_u16(), out, etag));
        }
        Err(Error::Other("too many redirects".into()))
    };

    tokio::time::timeout(job.timeout, fut).await.unwrap_or(Err(Error::Offline))
}

#[allow(clippy::too_many_arguments)]
pub fn http_exchange_with(
    method: reqwest::Method,
    url: &str,
    accept: Option<&'static str>,
    headers: Vec<(String, String)>,
    body: Option<String>,
    limit: u64,
    timeout: Duration,
    follow_redirects: bool,
) -> Result<(u16, Vec<u8>), Error> {
    let (status, out, _etag) = http_exchange_full(
        method,
        url,
        accept,
        headers,
        body,
        limit,
        timeout,
        follow_redirects,
    )?;
    Ok((status, out))
}

#[allow(clippy::too_many_arguments)]
pub fn http_exchange_full(
    method: reqwest::Method,
    url: &str,
    accept: Option<&'static str>,
    headers: Vec<(String, String)>,
    body: Option<String>,
    limit: u64,
    timeout: Duration,
    follow_redirects: bool,
) -> Result<(u16, Vec<u8>, Option<String>), Error> {
    let allow_http = sites::allow_plain_http(url);
    let parsed = reqwest::Url::parse(url).map_err(|e| Error::Other(format!("invalid URL: {e}")))?;
    check_http_scheme(&parsed, allow_http)?;
    let http = store_http()?;
    let (reply_tx, reply_rx) = std::sync::mpsc::channel();
    http.tx
        .send(HttpMsg::One {
            spec: HttpSpec {
                method,
                url: url.to_string(),
                accept,
                headers,
                body,
                limit,
                timeout,
                follow_redirects,
            },
            reply: reply_tx,
        })
        .map_err(|_| Error::Other("store HTTP worker unavailable".into()))?;
    reply_rx
        .recv()
        .map_err(|_| Error::Other("store HTTP worker dropped request".into()))?
}

fn http_exchange(
    method: reqwest::Method,
    url: &str,
    accept: Option<&'static str>,
    body: Option<String>,
    limit: u64,
    timeout: Duration,
) -> Result<(u16, Vec<u8>), Error> {
    http_exchange_with(method, url, accept, Vec::new(), body, limit, timeout, true)
}

pub fn get_many(urls: &[String], headers_per_url: &[Vec<(String, String)>], limit: u64) -> Vec<Result<Vec<u8>, Error>> {
    let http = match store_http() {
        Ok(http) => http,
        Err(err) => return urls.iter().map(|_| Err(err.clone())).collect(),
    };
    let mut specs = Vec::with_capacity(urls.len());
    for (i, url) in urls.iter().enumerate() {
        let allow_http = sites::allow_plain_http(url);
        if let Err(err) = reqwest::Url::parse(url)
            .map_err(|e| Error::Other(format!("invalid URL: {e}")))
            .and_then(|parsed| check_http_scheme(&parsed, allow_http))
        {
            return urls.iter().map(|_| Err(err.clone())).collect();
        }
        specs.push(HttpSpec {
            method: reqwest::Method::GET,
            url: url.clone(),
            accept: Some("application/json"),
            headers: headers_per_url.get(i).cloned().unwrap_or_default(),
            body: None,
            limit,
            timeout: Duration::from_secs(30),
            follow_redirects: true,
        });
    }
    let (reply_tx, reply_rx) = std::sync::mpsc::channel();
    if http.tx.send(HttpMsg::Batch { specs, reply: reply_tx }).is_err() {
        return urls.iter().map(|_| Err(Error::Other("store HTTP worker unavailable".into()))).collect();
    }
    match reply_rx.recv() {
        Ok(results) => results
            .into_iter()
            .map(|res| res.and_then(|(status, out)| json_status(status, out)))
            .collect(),
        Err(_) => urls.iter().map(|_| Err(Error::Other("store HTTP worker dropped request".into()))).collect(),
    }
}

pub fn http_get_image(url: &str, limit: u64) -> Result<(u16, Vec<u8>), Error> {
    http_exchange(reqwest::Method::GET, url, None, None, limit, Duration::from_secs(60))
}

pub fn http_get_video(url: &str, limit: u64) -> Result<(u16, Vec<u8>), Error> {
    http_exchange(reqwest::Method::GET, url, None, None, limit, Duration::from_secs(120))
}

pub fn json_status(status: u16, out: Vec<u8>) -> Result<Vec<u8>, Error> {
    if (200..300).contains(&status) {
        return Ok(out);
    }
    #[derive(Deserialize)]
    struct Problem {
        code: String,
        message: String,
    }
    #[derive(Deserialize)]
    struct Wrapped {
        error: Problem,
    }
    match serde_json::from_slice::<Wrapped>(&out) {
        Ok(w) => Err(Error::Api { status, code: w.error.code, message: w.error.message }),
        Err(_) => Err(unexplained(status)),
    }
}

/// An answer without the API's error: the server is down, or answered something else.
pub fn unexplained(status: u16) -> Error {
    if status >= 500 || status == 0 {
        Error::Offline
    } else {
        Error::Api { status, code: "http".into(), message: format!("gizlet.io answered {status}") }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_gzip_limited_decompresses_and_enforces_size_limit() {
        use flate2::write::GzEncoder;
        use flate2::Compression;
        use std::io::Write as _;

        let raw = br#"{"epoch":1,"rev":209,"upserts":["contra","mario"]}"#;
        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        enc.write_all(raw).unwrap();
        let compressed = enc.finish().unwrap();

        let decoded = decode_gzip_limited(&compressed, 1024).expect("decode gzip");
        assert_eq!(decoded, raw);
        let err = decode_gzip_limited(&compressed, 16).expect_err("must reject oversized decoded body");
        assert!(err.to_string().contains("exceeds size limit"), "unexpected err: {err}");
    }

    #[test]
    fn canonical_fallback_matches_only_official_mirrors_and_respects_epoch_ttl() {
        let u = reqwest::Url::parse("https://gizlet.cc/api/v1/me/gateways?x=1").unwrap();
        let (host, canonical) = canonical_fallback_url(&u).expect("gizlet.cc should fall back");
        assert_eq!(host, "gizlet.cc");
        assert_eq!(canonical.as_str(), "https://gizlet.io/api/v1/me/gateways?x=1");

        for ineligible in [
            "https://gizlet.io/api/v1/me/gateways",
            "https://dl.gizway.com/assets/releases/v1/a.img.gz",
            "https://staging.gizlet.io/api/v1/me/gateways",
            "https://gizlet.cc:8443/api/v1/me/gateways",
            "http://gizlet.cc/api/v1/me/gateways",
            "http://127.0.0.1:8787/api/v1/me/gateways",
        ] {
            let parsed = reqwest::Url::parse(ineligible).unwrap();
            assert!(canonical_fallback_url(&parsed).is_none(), "{ineligible}");
        }

        assert_eq!(
            rewrite_header_for_canonical("Origin", "https://gizlet.cc", Some("gizlet.cc")),
            "https://gizlet.io"
        );
        assert_eq!(
            rewrite_header_for_canonical("Authorization", "Bearer secret", Some("gizlet.cc")),
            "Bearer secret"
        );

        clear_canonical_fallback("gizlet.cc");
        let base = BootInstant::from_millis(10_000);
        record_canonical_fallback_at("gizlet.cc", 1, base);
        assert!(is_canonical_fallen_back_at("gizlet.cc", 1, base + Duration::from_secs(60)));
        assert!(!is_canonical_fallen_back_at("gizlet.cc", 2, base + Duration::from_secs(60)));
        assert!(!is_canonical_fallen_back_at(
            "gizlet.cc",
            1,
            base + gizlet_base::mirror_ip::FALLBACK_TTL + Duration::from_secs(1)
        ));
        clear_canonical_fallback("gizlet.cc");
    }

    #[test]
    fn control_plane_origins_promotes_sticky_canonical_and_respects_epoch_ttl() {
        let host = "lan-origins-test.gizlet.cc";
        let mirror = format!("https://{host}");
        let base = BootInstant::from_millis(20_000);
        clear_canonical_fallback(host);

        // Cold cache: mirror stays primary with canonical fallback.
        assert_eq!(
            resolve_control_plane_origins(&mirror, host, Some(sites::CANONICAL), 1, base),
            (mirror.clone(), Some(sites::CANONICAL.to_string()))
        );

        // Active sticky fallback in same epoch: canonical is promoted to primary.
        record_canonical_fallback_at(host, 1, base);
        assert_eq!(
            resolve_control_plane_origins(
                &mirror,
                host,
                Some(sites::CANONICAL),
                1,
                base + Duration::from_secs(60),
            ),
            (sites::CANONICAL.to_string(), Some(mirror.clone()))
        );

        // Different network epoch invalidates sticky fallback and restores mirror primary.
        assert_eq!(
            resolve_control_plane_origins(
                &mirror,
                host,
                Some(sites::CANONICAL),
                2,
                base + Duration::from_secs(60),
            ),
            (mirror.clone(), Some(sites::CANONICAL.to_string()))
        );

        // Expired TTL also restores mirror primary.
        record_canonical_fallback_at(host, 3, base);
        assert_eq!(
            resolve_control_plane_origins(
                &mirror,
                host,
                Some(sites::CANONICAL),
                3,
                base + gizlet_base::mirror_ip::FALLBACK_TTL + Duration::from_secs(1),
            ),
            (mirror.clone(), Some(sites::CANONICAL.to_string()))
        );

        // Canonical origin or GIZLET_MIRROR override (no fallback) passes through untouched.
        assert_eq!(
            resolve_control_plane_origins(sites::CANONICAL, sites::DEFAULT_HOST, None, 3, base),
            (sites::CANONICAL.to_string(), None)
        );
        clear_canonical_fallback(host);
    }

    #[test]
    fn dns_loopback_rejection_counts_as_connect_error_for_canonical_retry() {
        use reqwest::dns::{Name, Resolve, Resolving};
        use std::net::{IpAddr, Ipv4Addr, SocketAddr};

        struct HijackedDns;
        impl Resolve for HijackedDns {
            fn resolve(&self, name: Name) -> Resolving {
                let host = name.as_str().to_string();
                Box::pin(async move {
                    let addrs = [SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)];
                    let kept = gizlet_base::http::filter_public_addrs(&host, addrs)?;
                    Ok(Box::new(kept.into_iter()) as reqwest::dns::Addrs)
                })
            }
        }

        gizlet_base::http::install_tls();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let err = rt.block_on(async {
            let client = reqwest::Client::builder()
                .dns_resolver(Arc::new(HijackedDns))
                .build()
                .unwrap();
            client.post("https://gizlet.cc/api/v1/test").send().await.unwrap_err()
        });
        assert!(err.is_connect(), "expected connect error for DNS loopback rejection: {err:?}");
        assert!(is_canonical_retry_safe(&reqwest::Method::POST, &err));
    }

    #[test]
    fn stalled_sticky_canonical_clears_cache_and_recovers_only_idempotent_requests() {
        use tokio::io::AsyncReadExt as _;
        use tokio::net::TcpListener;

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let stall_task = tokio::spawn(async move {
                while let Ok((mut stream, _)) = listener.accept().await {
                    tokio::spawn(async move {
                        let mut buf = [0u8; 512];
                        let _ = stream.read(&mut buf).await;
                        tokio::time::sleep(Duration::from_secs(5)).await;
                    });
                }
            });

            let client = reqwest::Client::builder().build().unwrap();
            let url = format!("http://{addr}/api/v1/store");
            let host = "stalled-sticky-test.gizlet.cc";
            let now = BootInstant::now();

            // 1. Stalled idempotent GET clears sticky cache and returns Ok(None) to retry mirror.
            record_canonical_fallback_at(host, 1, now);
            assert!(is_canonical_fallen_back_at(host, 1, now));
            let res = try_sticky_canonical(
                client.get(&url),
                &reqwest::Method::GET,
                host,
                Duration::from_millis(120),
            )
            .await
            .unwrap();
            assert!(res.is_none(), "stalled GET should fall back to mirror");
            assert!(!is_canonical_fallen_back_at(host, 1, now), "sticky cache must be cleared on stall");

            // 2. Stalled non-idempotent POST clears sticky cache and returns Err(Offline) without replaying.
            record_canonical_fallback_at(host, 1, now);
            let err = try_sticky_canonical(
                client.post(&url),
                &reqwest::Method::POST,
                host,
                Duration::from_millis(120),
            )
            .await
            .unwrap_err();
            assert_eq!(err, Error::Offline);
            assert!(!is_canonical_fallen_back_at(host, 1, now), "sticky cache must be cleared on POST stall");

            stall_task.abort();
        });
    }

    #[test]
    fn loopback_dns_is_blocked_by_default_and_allowed_only_for_explicit_local_overrides() {
        use std::ffi::OsStr;

        assert!(!allow_loopback_dns_with(false, None));
        assert!(!allow_loopback_dns_with(false, Some(OsStr::new(""))));
        assert!(allow_loopback_dns_with(true, None));
        assert!(allow_loopback_dns_with(false, Some(OsStr::new("/tmp/store/ca.crt"))));
    }
}
