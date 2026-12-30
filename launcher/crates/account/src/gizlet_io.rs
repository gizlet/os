//! Requests to gizlet.io's API, which the Store and the device's account make with one client.
//!
//! A thread of its own runs them all with reqwest: over HTTPS (plain HTTP only when `GIZLET_MIRROR`
//! names such a site), with at most three redirects, and none for a request that carries the
//! device's credentials. Requests without credentials may go to a mirror's address directly
//! ([`gizlet_base::mirror_ip`]).

use gizlet_base::sites;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, OnceLock};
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

fn build_store_default_client() -> Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .pool_idle_timeout(gizlet_base::mirror_ip::POOL_IDLE_TIMEOUT)
        .pool_max_idle_per_host(6)
        .user_agent(gizlet_base::http::user_agent())
        .build()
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
            let mut ip_candidate = if redirect_fallback.is_none()
                && job.timeout > Duration::from_secs(2)
                && gizlet_base::mirror_ip::is_safe_unauthenticated(method.as_str(), has_auth)
            {
                gizlet_base::mirror_ip::candidate_ip_url_async(current.as_str(), None).await
            } else {
                None
            };
            let ip_send_timeout = (job.timeout / 2).clamp(Duration::from_secs(2), Duration::from_secs(10));
            let has_accept_enc = job
                .headers
                .iter()
                .any(|(n, _)| n.eq_ignore_ascii_case("accept-encoding"));
            let mut pending_fallback: Option<(String, Option<u16>)> = redirect_fallback.take();
            let mut epoch_retried = false;
            let mut response = loop {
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
                let mut req = active_client.request(method.clone(), target_url);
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
                    req = req.header(name.as_str(), value.as_str());
                }
                if let Some(payload) = &body {
                    req = req
                        .header(reqwest::header::CONTENT_TYPE, "application/json")
                        .body(payload.clone());
                }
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
                        }
                        break resp;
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
                        return Err(map_reqwest_error(err));
                    }
                }
            };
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
                    if let Some(candidate) = ip_candidate.take() {
                        if next.origin() == current.origin() {
                            redirect_fallback = Some((candidate.logical_host, Some(status.as_u16())));
                        }
                    }
                    if matches!(status.as_u16(), 301..=303) && method == reqwest::Method::POST {
                        method = reqwest::Method::GET;
                        body = None;
                    }
                    current = next;
                    same_origin = same_origin && current.origin() == initial_origin;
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
}
