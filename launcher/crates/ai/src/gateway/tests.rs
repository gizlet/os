//! The gateway against a fake gizlet.io on loopback.

use super::*;
use std::sync::atomic::AtomicUsize;
use std::sync::Mutex as StdMutex;
use std::time::Instant;

/// A request the fake site received.
#[derive(Clone, Debug)]
struct Seen {
    path: String,
    authorization: Option<String>,
    body: Vec<u8>,
}

/// The fake site: what it saw, and whether a request it was answering was dropped.
#[derive(Clone, Default)]
struct Site {
    seen: Arc<StdMutex<Vec<Seen>>>,
    started: Arc<AtomicUsize>,
    dropped: Arc<AtomicBool>,
}

/// Marks its request dropped when the fake site stops answering it.
struct Guard(Arc<AtomicBool>);

impl Drop for Guard {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

fn json(status: u16, value: serde_json::Value) -> Response<Body> {
    let mut response = Response::new(full(Bytes::from(value.to_string())));
    *response.status_mut() = StatusCode::from_u16(status).unwrap();
    response.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    response
}

fn sse(stream: impl futures_util::Stream<Item = Result<Frame<Bytes>, Error>> + Send + 'static) -> Response<Body> {
    let mut response = Response::new(StreamBody::new(stream).boxed_unsync());
    response.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
    response
}

impl Site {
    async fn answer(self, request: Request<Incoming>) -> Response<Body> {
        let path = request.uri().path().to_string();
        let query = request.uri().query().unwrap_or_default().to_string();
        let authorization = request.headers().get(header::AUTHORIZATION).map(|v| v.to_str().unwrap().to_string());
        self.started.fetch_add(1, Ordering::SeqCst);
        let guard = Guard(self.dropped.clone());
        let body = request.into_body().collect().await.map(|b| b.to_bytes().to_vec()).unwrap_or_default();
        self.seen.lock().unwrap().push(Seen { path: format!("{path}{}", if query.is_empty() { String::new() } else { format!("?{query}") }), authorization, body: body.clone() });
        let text = String::from_utf8_lossy(&body).to_string();
        match path.as_str() {
            "/api/v1/models" => json(200, serde_json::json!({ "object": "list", "data": [{ "id": "gizlet/test", "types": ["chat"] }] })),
            // `?model=status-<code>` answers that status.
            "/api/v1/audio/voices" => {
                let status: u16 = query.trim_start_matches("model=status-").parse().unwrap_or(200);
                let code = if status == 403 { "openrouter_unlinked" } else { "site_said_so" };
                json(status, serde_json::json!({ "error": { "type": code, "code": code, "message": "from the site" } }))
            }
            "/api/v1/chat/completions" if text.contains("forever") => {
                sse(futures_util::stream::unfold((guard, 0), |(guard, n)| async move {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    Some((Ok(Frame::data(Bytes::from(format!("data: {n}\n\n")))), (guard, n + 1)))
                }))
            }
            "/api/v1/chat/completions" if text.contains("slow") => {
                tokio::time::sleep(Duration::from_secs(30)).await;
                drop(guard);
                json(200, serde_json::json!({}))
            }
            "/api/v1/chat/completions" => sse(futures_util::stream::iter(0..2).then(|n| async move {
                if n == 1 {
                    tokio::time::sleep(Duration::from_millis(400)).await;
                }
                Ok(Frame::data(Bytes::from(format!("data: {n}\n\n"))))
            })),
            _ => json(200, serde_json::json!({ "received": body.len() })),
        }
    }

    /// Starts the fake site; its origin.
    async fn start(&self) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let site = self.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let site = site.clone();
                let service = service_fn(move |request| {
                    let site = site.clone();
                    async move { Ok::<_, Infallible>(site.answer(request).await) }
                });
                tokio::spawn(http1::Builder::new().serve_connection(TokioIo::new(stream), service));
            }
        });
        origin
    }
}

/// A data root with the switch and, if `signed_in`, a session.
fn prefix(name: &str, enabled: bool, signed_in: bool) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("gizlet-ai-gateway-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("device/store")).unwrap();
    AiSettings { enabled }.save(&dir).unwrap();
    if signed_in {
        std::fs::write(dir.join("device/store/session"), "authorization: Bearer test-session\n").unwrap();
        std::fs::write(dir.join("device/store/account.json"), r#"{"origin":"https://gizlet.io","name":"Mae"}"#).unwrap();
    }
    dir
}

/// Starts a gateway for `prefix` forwarding to `upstream`; its base URL and address.
async fn gateway(prefix: PathBuf, upstream: &str, tune: impl FnOnce(&mut Config)) -> (String, String) {
    gizlet_base::http::install_tls();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let mut config = Config::new(prefix);
    config.host = address.clone();
    config.upstream = Some(upstream.to_string());
    config.json_limit = 1024;
    config.upload_limit = 4096;
    tune(&mut config);
    let gateway = Arc::new(Gateway::new(config).unwrap());
    tokio::spawn(run(listener, gateway, std::future::pending()));
    (format!("http://{address}/v1"), address)
}

fn app() -> reqwest::Client {
    gizlet_base::http::install_tls();
    reqwest::Client::builder().no_proxy().build().unwrap()
}

async fn error_code(response: reqwest::Response) -> (u16, String, String) {
    let status = response.status().as_u16();
    let body: serde_json::Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    (status, body["error"]["code"].as_str().unwrap_or_default().into(), body["error"]["message"].as_str().unwrap_or_default().into())
}

async fn eventually(what: &str, check: impl Fn() -> bool) {
    for _ in 0..100 {
        if check() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("{what} never happened");
}

#[tokio::test]
async fn forwards_with_the_handhelds_session_and_ignores_the_apps_key() {
    let site = Site::default();
    let origin = site.start().await;
    let (base, _) = gateway(prefix("forward", true, true), &origin, |_| {}).await;
    let response = app().get(format!("{base}/models")).bearer_auth("an-apps-key").send().await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["cache-control"], "no-store");
    let body: serde_json::Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    assert_eq!(body["data"][0]["types"][0], "chat");
    let seen = site.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].path, "/api/v1/models");
    assert_eq!(seen[0].authorization.as_deref(), Some("Bearer test-session"));
}

#[tokio::test]
async fn answers_only_its_own_host_routes_and_methods() {
    let site = Site::default();
    let origin = site.start().await;
    let (base, _) = gateway(prefix("host", true, true), &origin, |_| {}).await;
    let rebound = app().get(format!("{base}/models")).header("host", "evil.example:8766").send().await.unwrap();
    assert_eq!(error_code(rebound).await.0, 403);
    let (status, code, _) = error_code(app().get(format!("{base}/embeddings")).send().await.unwrap()).await;
    assert_eq!((status, code.as_str()), (404, "not_found"));
    let (status, code, _) = error_code(app().get(format!("{base}/chat/completions")).send().await.unwrap()).await;
    assert_eq!((status, code.as_str()), (405, "method_not_allowed"));
    assert!(site.seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn refuses_what_a_browser_sends_for_a_web_page() {
    let site = Site::default();
    let origin = site.start().await;
    let (base, _) = gateway(prefix("origin", true, true), &origin, |_| {}).await;
    let upload = || app().post(format!("{base}/audio/transcriptions")).header("content-type", "multipart/form-data; boundary=x").body("x");
    for (name, value) in [("origin", "https://evil.example"), ("origin", "null"), ("sec-fetch-site", "cross-site")] {
        let (status, code, _) = error_code(upload().header(name, value).send().await.unwrap()).await;
        assert_eq!((status, code.as_str()), (403, "forbidden_origin"), "{name}: {value}");
    }
    assert!(site.seen.lock().unwrap().is_empty());
    assert_eq!(upload().header("sec-fetch-site", "none").send().await.unwrap().status(), 200, "typed by the user, not a page");
}

#[tokio::test]
async fn needs_the_switch_and_a_session() {
    let site = Site::default();
    let origin = site.start().await;
    let (off, _) = gateway(prefix("off", false, true), &origin, |_| {}).await;
    let (status, code, _) = error_code(app().get(format!("{off}/models")).send().await.unwrap()).await;
    assert_eq!((status, code.as_str()), (403, "ai_disabled"));
    let (signed_out, _) = gateway(prefix("signed-out", true, false), &origin, |_| {}).await;
    let (status, code, _) = error_code(app().get(format!("{signed_out}/models")).send().await.unwrap()).await;
    assert_eq!((status, code.as_str()), (401, "account_required"));
    assert!(site.seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn says_what_the_sites_errors_mean() {
    let site = Site::default();
    let origin = site.start().await;
    let (base, _) = gateway(prefix("errors", true, true), &origin, |_| {}).await;
    for (asked, status, code) in [
        (401, 401, "account_expired"),
        (403, 403, "openrouter_unlinked"),
        (402, 402, "insufficient_credits"),
        (429, 429, "rate_limited"),
        (500, 502, "upstream_error"),
        (400, 400, "site_said_so"),
    ] {
        let response = app().get(format!("{base}/audio/voices?model=status-{asked}")).send().await.unwrap();
        let (got, got_code, message) = error_code(response).await;
        assert_eq!((got, got_code.as_str()), (status, code), "the site answered {asked}");
        if code == "openrouter_unlinked" {
            assert!(message.contains(&format!("{origin}/account")), "{message}");
        }
        if asked == 400 {
            assert_eq!(message, "from the site", "the app's own mistake passes through");
        }
    }
}

#[tokio::test]
async fn is_offline_when_the_site_cannot_be_reached() {
    let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", closed.local_addr().unwrap());
    drop(closed);
    let (base, _) = gateway(prefix("offline", true, true), &origin, |_| {}).await;
    let (status, code, _) = error_code(app().get(format!("{base}/models")).send().await.unwrap()).await;
    assert_eq!((status, code.as_str()), (503, "offline"));
}

#[tokio::test]
async fn streams_each_chunk_as_it_arrives() {
    let site = Site::default();
    let origin = site.start().await;
    let (base, _) = gateway(prefix("stream", true, true), &origin, |_| {}).await;
    let started = Instant::now();
    let response = app().post(format!("{base}/chat/completions")).header("content-type", "application/json").body(r#"{"messages":[]}"#).send().await.unwrap();
    assert_eq!(response.headers()["content-type"], "text/event-stream");
    let mut stream = response.bytes_stream();
    let first = stream.next().await.unwrap().unwrap();
    let first_at = started.elapsed();
    let second = stream.next().await.unwrap().unwrap();
    assert_eq!((&first[..], &second[..]), (&b"data: 0\n\n"[..], &b"data: 1\n\n"[..]));
    assert!(first_at < Duration::from_millis(300), "the first chunk waited {first_at:?} for the second");
    assert!(started.elapsed() >= Duration::from_millis(400));
}

#[tokio::test]
async fn forwards_uploads_up_to_their_limit() {
    let site = Site::default();
    let origin = site.start().await;
    let (base, _) = gateway(prefix("limits", true, true), &origin, |_| {}).await;
    let recording = vec![7u8; 3000];
    let response = app().post(format!("{base}/audio/transcriptions")).header("content-type", "multipart/form-data; boundary=x").body(recording.clone()).send().await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(site.seen.lock().unwrap().last().unwrap().body, recording);
    // Declared too large: refused before the site hears of it.
    let declared = app().post(format!("{base}/chat/completions")).header("content-type", "application/json").body(format!(r#"{{"pad":"{}"}}"#, "x".repeat(2000))).send().await.unwrap();
    assert_eq!(error_code(declared).await.1, "request_too_large");
    // Streamed with no length: cut off as it passes the limit.
    let chunks = futures_util::stream::iter((0..5).map(|_| Ok::<_, std::io::Error>(Bytes::from(vec![1u8; 1000]))));
    let streamed = app().post(format!("{base}/audio/transcriptions")).header("content-type", "multipart/form-data; boundary=x").body(reqwest::Body::wrap_stream(chunks)).send().await.unwrap();
    assert_eq!(error_code(streamed).await, (413, "request_too_large".into(), message("request_too_large", message_language(std::path::Path::new("/nonexistent")), "", 0)));
}

#[tokio::test]
async fn an_app_that_leaves_ends_the_sites_request() {
    // In the middle of a stream.
    let site = Site::default();
    let origin = site.start().await;
    let (base, _) = gateway(prefix("leave-stream", true, true), &origin, |_| {}).await;
    let response = app().post(format!("{base}/chat/completions")).body("forever").header("content-type", "application/json").send().await.unwrap();
    let mut stream = response.bytes_stream();
    stream.next().await.unwrap().unwrap();
    assert!(!site.dropped.load(Ordering::SeqCst));
    drop(stream);
    eventually("the site's stream ending", || site.dropped.load(Ordering::SeqCst)).await;

    // Before the first token.
    let site = Site::default();
    let origin = site.start().await;
    let (base, _) = gateway(prefix("leave-early", true, true), &origin, |_| {}).await;
    let impatient = reqwest::Client::builder().no_proxy().timeout(Duration::from_millis(300)).build().unwrap();
    assert!(impatient.post(format!("{base}/chat/completions")).body("slow").header("content-type", "application/json").send().await.is_err());
    eventually("the site's request ending", || site.dropped.load(Ordering::SeqCst)).await;
}

#[tokio::test]
async fn a_stream_keeps_its_place_until_it_ends() {
    let site = Site::default();
    let origin = site.start().await;
    let (base, _) = gateway(prefix("calls", true, true), &origin, |config| config.max_calls = 1).await;
    let first = app().post(format!("{base}/chat/completions")).body("forever").header("content-type", "application/json").send().await.unwrap();
    let mut stream = first.bytes_stream();
    stream.next().await.unwrap().unwrap();
    let waiting = tokio::spawn({
        let base = base.clone();
        async move { app().get(format!("{base}/models")).send().await.unwrap().status() }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(site.started.load(Ordering::SeqCst), 1, "the second call waits for the first");
    drop(stream);
    assert_eq!(waiting.await.unwrap(), 200);
    assert_eq!(site.started.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_queued_request_is_refused_once_ai_is_turned_off() {
    let site = Site::default();
    let origin = site.start().await;
    let root = prefix("queued-off", true, true);
    let (base, _) = gateway(root.clone(), &origin, |config| config.max_calls = 1).await;
    let first = app().post(format!("{base}/chat/completions")).body("forever").header("content-type", "application/json").send().await.unwrap();
    let mut stream = first.bytes_stream();
    stream.next().await.unwrap().unwrap();
    let waiting = tokio::spawn({
        let base = base.clone();
        async move { error_code(app().get(format!("{base}/models")).send().await.unwrap()).await }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    AiSettings { enabled: false }.save(&root).unwrap();
    drop(stream);
    let (status, code, _) = waiting.await.unwrap();
    assert_eq!((status, code.as_str()), (403, "ai_disabled"));
    assert_eq!(site.started.load(Ordering::SeqCst), 1, "the queued request never reached the site");
}

#[tokio::test]
async fn stops_taking_requests_when_told_to() {
    gizlet_base::http::install_tls();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let mut config = Config::new(prefix("stop", true, true));
    config.host = address.to_string();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let running = tokio::spawn(run(listener, Arc::new(Gateway::new(config).unwrap()), async move {
        let _ = stopped.await;
    }));
    stop.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), running).await.expect("the gateway stopped").unwrap();
    assert!(tokio::net::TcpStream::connect(address).await.is_err(), "nothing listens after a stop");
}
