//! Direct IPv4 HTTPS (no SNI) preference with automatic domain fallback for official mirrors.
//!
//! Only official mirror hosts (e.g. `gizlet.cc`, or non-canonical hosts from `MirrorTable`) use
//! this path. The primary origin (`gizlet.io`), download CDN (`dl.gizway.com`), literal IP URLs,
//! and non-default ports always stay on their original URL.
//!
//! When an official mirror host has an IPv4 A record and is not currently in the 10-minute
//! fallback window, requests connect to `https://<resolved_ipv4>/...` without overriding `Host`
//! and without sending SNI. `reqwest` paths use `DualSanVerifier` to require BOTH standard CA
//! chain + IP SAN validation for `<resolved_ipv4>` AND a matching `DNS` SAN for `<logical_host>`.
//! Pure-IPv6 resolution, connection/TLS/timeout errors, HTTP 4xx/5xx responses, or redirects back
//! to the logical mirror host record a 10-minute fallback to the domain name.

use std::collections::HashMap;
use std::fs::File;
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::WebPkiServerVerifier;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, Error as TlsError, RootCertStore, SignatureScheme};

use crate::network::{self, BootInstant};
use crate::sites::{MirrorTable, DEFAULT_HOST};

pub const FALLBACK_TTL: Duration = Duration::from_secs(10 * 60);
/// Idle pool timeout kept well below typical reverse-proxy keep-alive (~60 s)
/// to avoid server-close / client-write races while awake.
pub const POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(25);
const DOWNLOAD_CDN_HOST: &str = "dl.gizway.com";
const DEFAULT_MIRROR_HOST: &str = "gizlet.cc";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FallbackEntry {
    epoch: u64,
    until: BootInstant,
}

static FALLBACK_CACHE: OnceLock<Mutex<HashMap<String, FallbackEntry>>> = OnceLock::new();
static SYSTEM_ROOTS: OnceLock<Option<Arc<RootCertStore>>> = OnceLock::new();
static BASE_VERIFIER: OnceLock<Option<Arc<WebPkiServerVerifier>>> = OnceLock::new();

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ClientProfile {
    Store,
    Transfer,
    Ota,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolveV4 {
    /// DNS resolved one or more IPv4 addresses.
    Ipv4(Vec<Ipv4Addr>),
    /// DNS succeeded and returned only IPv6 addresses (no A record).
    Ipv6Only,
    /// DNS lookup failed, timed out, or returned no addresses at all (transient/offline).
    Failed,
}

#[derive(Debug)]
struct DualSanVerifier {
    inner: Arc<WebPkiServerVerifier>,
    expected_dns: ServerName<'static>,
}

impl DualSanVerifier {
    fn from_verifier(inner: Arc<WebPkiServerVerifier>, logical_host: &str) -> Option<Self> {
        let expected_dns = ServerName::try_from(logical_host.to_ascii_lowercase()).ok()?;
        match expected_dns {
            ServerName::DnsName(_) => Some(Self { inner, expected_dns }),
            _ => None,
        }
    }

    #[cfg(test)]
    fn new(roots: Arc<RootCertStore>, logical_host: &str) -> Option<Self> {
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let inner = WebPkiServerVerifier::builder_with_provider(roots, provider).build().ok()?;
        Self::from_verifier(inner, logical_host)
    }
}

impl ServerCertVerifier for DualSanVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        // 1) Standard WebPKI validation for the connected IP literal (no SNI).
        self.inner.verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now)?;
        // 2) Same chain must also authenticate the logical mirror hostname (prevents DNS spoofing).
        self.inner.verify_server_cert(end_entity, intermediates, &self.expected_dns, ocsp_response, now)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

fn load_system_roots() -> Option<Arc<RootCertStore>> {
    SYSTEM_ROOTS
        .get_or_init(|| {
            let mut store = RootCertStore::empty();
            let mut candidates: Vec<String> = Vec::new();
            if let Ok(env_file) = std::env::var("SSL_CERT_FILE") {
                if !env_file.trim().is_empty() {
                    candidates.push(env_file);
                }
            }
            candidates.extend([
                "/etc/ssl/certs/ca-certificates.crt".to_string(),
                "/etc/ssl/cert.pem".to_string(),
                "/etc/pki/tls/certs/ca-bundle.crt".to_string(),
            ]);
            for path in candidates {
                let Ok(iter) = CertificateDer::pem_file_iter(&path) else {
                    continue;
                };
                for cert in iter.flatten() {
                    let _ = store.add(cert);
                }
                if !store.is_empty() {
                    return Some(Arc::new(store));
                }
            }
            None
        })
        .clone()
}

fn base_verifier() -> Option<Arc<WebPkiServerVerifier>> {
    BASE_VERIFIER
        .get_or_init(|| {
            let roots = load_system_roots()?;
            #[allow(deprecated)]
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            WebPkiServerVerifier::builder_with_provider(roots, provider).build().ok()
        })
        .clone()
}

/// Builds a fresh `reqwest::Client` whose TLS verifier requires both the connected IP SAN
/// and `DNS:<logical_host>`. Callers own the returned client inside the Tokio runtime that
/// drives it (never shared across destroyed runtimes). Returns `None` if system CA roots
/// cannot be loaded, in which case callers stay on domain HTTPS.
pub fn build_dual_san_client(logical_host: &str, profile: ClientProfile) -> Option<reqwest::Client> {
    crate::http::install_tls();
    let host = logical_host.to_ascii_lowercase();
    let base = base_verifier()?;
    let verifier = Arc::new(DualSanVerifier::from_verifier(base, &host)?);
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut tls_config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .ok()?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    tls_config.alpn_protocols = vec![b"http/1.1".to_vec()];

    let mut builder = reqwest::Client::builder()
        .use_preconfigured_tls(tls_config)
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(crate::http::user_agent());
    builder = match profile {
        ClientProfile::Store => builder
            .connect_timeout(Duration::from_secs(10))
            .pool_idle_timeout(POOL_IDLE_TIMEOUT)
            .pool_max_idle_per_host(6),
        ClientProfile::Transfer => builder
            .no_proxy()
            .referer(false)
            .connect_timeout(Duration::from_secs(15))
            .read_timeout(Duration::from_secs(30))
            .pool_idle_timeout(POOL_IDLE_TIMEOUT),
        ClientProfile::Ota => builder
            .no_proxy()
            .referer(false)
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(15))
            .pool_max_idle_per_host(0),
    };
    builder.build().ok()
}

/// Fetches a small unauthenticated metadata endpoint (such as `/api/v1/os/releases/latest`)
/// over direct IPv4 HTTPS with dual IP+DNS SAN verification. Returns `false` on any error,
/// timeout, 3xx redirect, or 4xx/5xx status so the caller falls back cleanly to domain HTTPS.
pub fn dual_san_fetch_to_file(
    candidate: &IpCandidate,
    destination: &Path,
    max_bytes: u64,
    device_id: Option<&str>,
) -> bool {
    let Some(client) = build_dual_san_client(&candidate.logical_host, ClientProfile::Ota) else {
        return false;
    };
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build() else {
        return false;
    };
    let url = candidate.url.clone();
    let device = device_id.map(str::to_owned);
    let result: Option<Vec<u8>> = runtime.block_on(async move {
        let mut req = client.get(&url);
        if let Some(id) = device {
            req = req.header("X-Gizlet-Device", id);
        }
        let mut resp = tokio::time::timeout(Duration::from_secs(10), req.send())
            .await
            .ok()?
            .ok()?;
        let status = resp.status();
        if status.is_redirection() || should_fallback_status(status.as_u16()) || !status.is_success() {
            return None;
        }
        if resp.content_length().is_some_and(|len| len > max_bytes) {
            return None;
        }
        let mut out = Vec::new();
        while let Some(chunk) = tokio::time::timeout(Duration::from_secs(10), resp.chunk())
            .await
            .ok()?
            .ok()?
        {
            if (out.len() as u64).saturating_add(chunk.len() as u64) > max_bytes {
                return None;
            }
            out.extend_from_slice(&chunk);
        }
        Some(out)
    });
    let Some(bytes) = result else {
        return false;
    };
    let Ok(mut file) = File::create(destination) else {
        return false;
    };
    if file.write_all(&bytes).is_err() {
        let _ = std::fs::remove_file(destination);
        return false;
    }
    true
}

fn cache() -> &'static Mutex<HashMap<String, FallbackEntry>> {
    FALLBACK_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IpCandidate {
    pub url: String,
    pub ip: Ipv4Addr,
    pub logical_host: String,
}

/// Returns `true` only for official mirror hostnames (such as `gizlet.cc`).
/// Never matches `gizlet.io`, `dl.gizway.com`, or literal IP addresses.
pub fn is_official_mirror_host(host: &str, mirrors: Option<&MirrorTable>) -> bool {
    let normalized = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if normalized.is_empty() || normalized == DEFAULT_HOST || normalized == DOWNLOAD_CDN_HOST {
        return false;
    }
    if normalized.parse::<IpAddr>().is_ok() {
        return false;
    }
    if normalized == DEFAULT_MIRROR_HOST {
        return true;
    }
    mirrors.is_some_and(|table| table.is_official(&normalized))
}

pub fn is_fallen_back(host: &str) -> bool {
    is_fallen_back_at(host, network::epoch(), BootInstant::now())
}

fn is_fallen_back_at(host: &str, epoch: u64, now: BootInstant) -> bool {
    let key = host.to_ascii_lowercase();
    let Ok(mut map) = cache().lock() else {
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

pub fn record_fallback(host: &str) {
    record_fallback_for(host, FALLBACK_TTL, network::epoch(), BootInstant::now());
}

/// Records fallback only when the subsequent domain HTTPS attempt actually
/// outperformed the failed direct-IP attempt:
/// - If direct-IP reached HTTP (`ip_status == Some(_)`), blame IP only when domain succeeded (`< 400`).
/// - If direct-IP failed at transport/TLS/timeout (`ip_status == None`), any non-5xx HTTP answer proves domain works.
pub fn confirm_fallback(host: &str, ip_status: Option<u16>, domain_status: u16) {
    confirm_fallback_at(host, ip_status, domain_status, network::epoch(), BootInstant::now());
}

fn confirm_fallback_at(
    host: &str,
    ip_status: Option<u16>,
    domain_status: u16,
    epoch: u64,
    now: BootInstant,
) {
    let domain_helped = match ip_status {
        Some(_) => domain_status < 400,
        None => domain_status < 500,
    };
    if domain_helped {
        record_fallback_for(host, FALLBACK_TTL, epoch, now);
    }
}

/// Records fallback after a domain `curl` retry completed successfully (HTTP 2xx).
pub fn confirm_fallback_succeeded(host: &str) {
    confirm_fallback(host, None, 200);
}

fn record_fallback_for(host: &str, ttl: Duration, epoch: u64, now: BootInstant) {
    let key = host.to_ascii_lowercase();
    if let Ok(mut map) = cache().lock() {
        map.insert(key, FallbackEntry { epoch, until: now + ttl });
    }
}

#[cfg(test)]
pub fn clear_cache() {
    if let Ok(mut map) = cache().lock() {
        map.clear();
    }
}

pub fn should_fallback_status(status: u16) -> bool {
    (400..=599).contains(&status)
}

/// Only safe, unauthenticated GET/HEAD requests use direct IP HTTPS:
/// - never replays non-idempotent mutations (POST/PUT/PATCH/DELETE)
/// - never exposes bearer tokens over an unauthenticated IP lookup
pub fn is_safe_unauthenticated(method: &str, has_authorization: bool) -> bool {
    !has_authorization && (method.eq_ignore_ascii_case("GET") || method.eq_ignore_ascii_case("HEAD"))
}

fn classify_addrs(addrs: impl IntoIterator<Item = SocketAddr>) -> ResolveV4 {
    let mut v4 = Vec::new();
    let mut saw_v6 = false;
    for addr in addrs {
        if crate::http::is_blocked_public_ip(addr.ip()) {
            continue;
        }
        match addr {
            SocketAddr::V4(addr4) => {
                let ip = *addr4.ip();
                if !v4.contains(&ip) {
                    v4.push(ip);
                }
            }
            SocketAddr::V6(_) => saw_v6 = true,
        }
    }
    if !v4.is_empty() {
        ResolveV4::Ipv4(v4)
    } else if saw_v6 {
        ResolveV4::Ipv6Only
    } else {
        ResolveV4::Failed
    }
}

pub fn resolve_ipv4(host: &str) -> ResolveV4 {
    let Ok(addrs) = (host, 443).to_socket_addrs() else {
        return ResolveV4::Failed;
    };
    classify_addrs(addrs)
}

async fn resolve_ipv4_async(host: &str) -> ResolveV4 {
    let lookup = tokio::net::lookup_host((host, 443));
    let Ok(Ok(addrs)) = tokio::time::timeout(Duration::from_secs(3), lookup).await else {
        return ResolveV4::Failed;
    };
    classify_addrs(addrs)
}

/// Returns a direct `https://<ipv4>/...` rewrite for `url` when `url` targets an eligible
/// official mirror host that is not in the fallback cache and resolves to an IPv4 address.
pub fn candidate_ip_url(url: &str, mirrors: Option<&MirrorTable>) -> Option<IpCandidate> {
    candidate_ip_url_with(url, mirrors, network::epoch(), BootInstant::now(), resolve_ipv4)
}

/// Async non-blocking variant for Tokio runtimes so slow DNS never stalls HTTP workers or cancel polling.
pub async fn candidate_ip_url_async(url: &str, mirrors: Option<&MirrorTable>) -> Option<IpCandidate> {
    let epoch = network::epoch();
    let now = BootInstant::now();
    let parsed = reqwest::Url::parse(url).ok()?;
    if parsed.scheme() != "https"
        || parsed.port().is_some_and(|port| port != 443)
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    if !is_official_mirror_host(&host, mirrors) || is_fallen_back_at(&host, epoch, now) {
        return None;
    }
    let ip = match resolve_ipv4_async(&host).await {
        ResolveV4::Ipv4(ips) => *ips.first()?,
        ResolveV4::Ipv6Only => {
            record_fallback_for(&host, FALLBACK_TTL, epoch, now);
            return None;
        }
        ResolveV4::Failed => return None,
    };
    let mut rewritten = parsed;
    rewritten.set_ip_host(IpAddr::V4(ip)).ok()?;
    let _ = rewritten.set_port(None);
    Some(IpCandidate {
        url: rewritten.to_string(),
        ip,
        logical_host: host,
    })
}

fn candidate_ip_url_with(
    url: &str,
    mirrors: Option<&MirrorTable>,
    epoch: u64,
    now: BootInstant,
    resolver: impl FnOnce(&str) -> ResolveV4,
) -> Option<IpCandidate> {
    let parsed = reqwest::Url::parse(url).ok()?;
    if parsed.scheme() != "https"
        || parsed.port().is_some_and(|port| port != 443)
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    if !is_official_mirror_host(&host, mirrors) || is_fallen_back_at(&host, epoch, now) {
        return None;
    }
    let ip = match resolver(&host) {
        ResolveV4::Ipv4(ips) => *ips.first()?,
        ResolveV4::Ipv6Only => {
            record_fallback_for(&host, FALLBACK_TTL, epoch, now);
            return None;
        }
        ResolveV4::Failed => return None,
    };
    let mut rewritten = parsed;
    rewritten.set_ip_host(IpAddr::V4(ip)).ok()?;
    let _ = rewritten.set_port(None);
    Some(IpCandidate {
        url: rewritten.to_string(),
        ip,
        logical_host: host,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eligibility_matches_only_official_mirrors() {
        assert!(is_official_mirror_host("gizlet.cc", None));
        assert!(is_official_mirror_host("GIZLET.CC.", None));
        assert!(!is_official_mirror_host("gizlet.io", None));
        assert!(!is_official_mirror_host("dl.gizway.com", None));
        assert!(!is_official_mirror_host("47.57.5.13", None));
        assert!(!is_official_mirror_host("::1", None));
        assert!(!is_official_mirror_host("example.com", None));
    }

    #[test]
    fn rewrites_mirror_url_without_losing_path_or_query() {
        clear_cache();
        let ip = Ipv4Addr::new(203, 0, 113, 10);
        let candidate = candidate_ip_url_with(
            "https://gizlet.cc/assets/releases/v1.0.0/manifest.json?a=1",
            None,
            1,
            BootInstant::from_millis(10_000),
            |host| {
                assert_eq!(host, "gizlet.cc");
                ResolveV4::Ipv4(vec![ip])
            },
        )
        .expect("mirror URL should rewrite to IP");
        assert_eq!(
            candidate.url,
            "https://203.0.113.10/assets/releases/v1.0.0/manifest.json?a=1"
        );
        assert_eq!(candidate.logical_host, "gizlet.cc");
        assert_eq!(candidate.ip, ip);
    }

    #[test]
    fn skips_primary_cdn_and_non_default_ports() {
        clear_cache();
        let resolver = |_: &str| panic!("resolver must not be called");
        let now = BootInstant::from_millis(10_000);
        assert!(candidate_ip_url_with("https://gizlet.io/api/v1/os/releases/latest", None, 1, now, resolver).is_none());
        assert!(candidate_ip_url_with("https://dl.gizway.com/assets/releases/v1.0.0/a.img.gz", None, 1, now, resolver).is_none());
        assert!(candidate_ip_url_with("https://gizlet.cc:8443/api/v1/featured", None, 1, now, resolver).is_none());
        assert!(candidate_ip_url_with("http://gizlet.cc/api/v1/featured", None, 1, now, resolver).is_none());
        assert!(candidate_ip_url_with("https://user@gizlet.cc/api/v1/featured", None, 1, now, resolver).is_none());
    }

    #[test]
    fn transient_dns_failure_does_not_poison_fallback_cache() {
        clear_cache();
        let base = BootInstant::from_millis(10_000);
        assert!(candidate_ip_url_with("https://gizlet.cc/api/v1/featured", None, 1, base, |_| ResolveV4::Failed).is_none());
        assert!(!is_fallen_back_at("gizlet.cc", 1, base + Duration::from_secs(1)));
        let recovered = candidate_ip_url_with(
            "https://gizlet.cc/api/v1/featured",
            None,
            1,
            base + Duration::from_secs(2),
            |_| ResolveV4::Ipv4(vec![Ipv4Addr::new(203, 0, 113, 10)]),
        );
        assert!(recovered.is_some());
    }

    #[test]
    fn ipv6_only_fallback_expires_after_ttl_or_epoch_change() {
        clear_cache();
        let base = BootInstant::from_millis(10_000);
        assert!(candidate_ip_url_with("https://gizlet.cc/api/v1/featured", None, 1, base, |_| ResolveV4::Ipv6Only).is_none());
        assert!(is_fallen_back_at("gizlet.cc", 1, base + Duration::from_secs(60)));
        assert!(candidate_ip_url_with(
            "https://gizlet.cc/api/v1/featured",
            None,
            1,
            base + Duration::from_secs(300),
            |_| panic!("should stay in fallback cache on same epoch"),
        )
        .is_none());
        // Epoch bump (suspend or network change) invalidates cache immediately even before TTL.
        assert!(!is_fallen_back_at("gizlet.cc", 2, base + Duration::from_secs(60)));

        // Re-record on epoch 2 and verify boottime TTL expiry.
        record_fallback_for("gizlet.cc", FALLBACK_TTL, 2, base);
        assert!(!is_fallen_back_at("gizlet.cc", 2, base + FALLBACK_TTL + Duration::from_secs(1)));
        let recovered = candidate_ip_url_with(
            "https://gizlet.cc/api/v1/featured",
            None,
            2,
            base + FALLBACK_TTL + Duration::from_secs(1),
            |_| ResolveV4::Ipv4(vec![Ipv4Addr::new(203, 0, 113, 10)]),
        );
        assert!(recovered.is_some());
    }

    #[test]
    fn confirm_fallback_only_records_when_domain_outperforms_ip() {
        clear_cache();
        let base = BootInstant::from_millis(10_000);
        // Both IP and domain return 404 (missing resource): do not poison fallback cache.
        confirm_fallback_at("gizlet.cc", Some(404), 404, 1, base);
        assert!(!is_fallen_back_at("gizlet.cc", 1, base + Duration::from_secs(1)));
        // Transport failure on IP followed by 502 on domain: do not poison fallback cache.
        confirm_fallback_at("gizlet.cc", None, 502, 1, base);
        assert!(!is_fallen_back_at("gizlet.cc", 1, base + Duration::from_secs(1)));
        // IP 421/404 followed by domain 200: confirm fallback.
        confirm_fallback_at("gizlet.cc", Some(421), 200, 1, base);
        assert!(is_fallen_back_at("gizlet.cc", 1, base + Duration::from_secs(1)));
        clear_cache();
        // IP transport failure followed by domain 404 (proves domain TLS/HTTP reached origin): confirm fallback.
        confirm_fallback_at("gizlet.cc", None, 404, 1, base);
        assert!(is_fallen_back_at("gizlet.cc", 1, base + Duration::from_secs(1)));
    }

    #[test]
    fn status_fallback_covers_4xx_and_5xx() {
        assert!(!should_fallback_status(200));
        assert!(!should_fallback_status(206));
        assert!(!should_fallback_status(307));
        assert!(should_fallback_status(400));
        assert!(should_fallback_status(404));
        assert!(should_fallback_status(421));
        assert!(should_fallback_status(502));
    }

    #[test]
    fn allows_only_unauthenticated_get_and_head() {
        assert!(is_safe_unauthenticated("GET", false));
        assert!(is_safe_unauthenticated("HEAD", false));
        assert!(!is_safe_unauthenticated("GET", true));
        assert!(!is_safe_unauthenticated("HEAD", true));
        assert!(!is_safe_unauthenticated("POST", false));
        assert!(!is_safe_unauthenticated("PUT", false));
    }

    #[test]
    fn classify_addrs_drops_loopback_and_unspecified() {
        assert_eq!(
            classify_addrs([
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 443),
                SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 443),
            ]),
            ResolveV4::Failed
        );
        assert_eq!(
            classify_addrs([
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 443),
                SocketAddr::new(IpAddr::V4(Ipv4Addr::new(144, 34, 144, 189)), 443),
            ]),
            ResolveV4::Ipv4(vec![Ipv4Addr::new(144, 34, 144, 189)])
        );
    }

    #[test]
    fn dual_san_verifier_builds_for_dns_hosts_and_rejects_ips() {
        crate::http::install_tls();
        let Some(roots) = load_system_roots() else {
            return;
        };
        assert!(DualSanVerifier::new(roots.clone(), "gizlet.cc").is_some());
        assert!(DualSanVerifier::new(roots, "47.57.5.13").is_none());
        assert!(build_dual_san_client("gizlet.cc", ClientProfile::Store).is_some());
        assert!(build_dual_san_client("gizlet.cc", ClientProfile::Ota).is_some());
    }
}
