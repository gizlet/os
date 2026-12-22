//! Direct IPv4 HTTPS (no SNI) preference with automatic domain fallback for official mirrors.
//!
//! Only official mirror hosts (e.g. `gizlet.cc`, or non-canonical hosts from `MirrorTable`) use
//! this path. The primary origin (`gizlet.io`), download CDN (`dl.gizway.com`), literal IP URLs,
//! and non-default ports always stay on their original URL.
//!
//! When an official mirror host has an IPv4 A record and is not currently in the 10-minute
//! fallback window, requests connect to `https://<resolved_ipv4>/...` without overriding `Host`
//! and with full TLS verification (system root CAs + IP SAN matching `<resolved_ipv4>`).
//! Pure-IPv6 resolution, connection/TLS/timeout errors, HTTP 4xx/5xx responses, or redirects back
//! to the logical mirror host record a 10-minute fallback to the domain name.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::sites::{MirrorTable, DEFAULT_HOST};

pub const FALLBACK_TTL: Duration = Duration::from_secs(10 * 60);
const DOWNLOAD_CDN_HOST: &str = "dl.gizway.com";
const DEFAULT_MIRROR_HOST: &str = "gizlet.cc";

static FALLBACK_CACHE: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();

fn cache() -> &'static Mutex<HashMap<String, Instant>> {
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
    is_fallen_back_at(host, Instant::now())
}

fn is_fallen_back_at(host: &str, now: Instant) -> bool {
    let key = host.to_ascii_lowercase();
    let Ok(mut map) = cache().lock() else {
        return false;
    };
    if let Some(&until) = map.get(&key) {
        if now < until {
            return true;
        }
        map.remove(&key);
    }
    false
}

pub fn record_fallback(host: &str) {
    record_fallback_for(host, FALLBACK_TTL, Instant::now());
}

fn record_fallback_for(host: &str, ttl: Duration, now: Instant) {
    let key = host.to_ascii_lowercase();
    if let Ok(mut map) = cache().lock() {
        map.insert(key, now + ttl);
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

pub fn resolve_ipv4(host: &str) -> Vec<Ipv4Addr> {
    let Ok(addrs) = (host, 443).to_socket_addrs() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for addr in addrs {
        if let SocketAddr::V4(v4) = addr {
            let ip = *v4.ip();
            if !out.contains(&ip) {
                out.push(ip);
            }
        }
    }
    out
}

async fn resolve_ipv4_async(host: &str) -> Vec<Ipv4Addr> {
    let lookup = tokio::net::lookup_host((host, 443));
    let Ok(Ok(addrs)) = tokio::time::timeout(Duration::from_secs(3), lookup).await else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for addr in addrs {
        if let SocketAddr::V4(v4) = addr {
            let ip = *v4.ip();
            if !out.contains(&ip) {
                out.push(ip);
            }
        }
    }
    out
}

/// Returns a direct `https://<ipv4>/...` rewrite for `url` when `url` targets an eligible
/// official mirror host that is not in the fallback cache and resolves to an IPv4 address.
pub fn candidate_ip_url(url: &str, mirrors: Option<&MirrorTable>) -> Option<IpCandidate> {
    candidate_ip_url_with(url, mirrors, Instant::now(), resolve_ipv4)
}

/// Async non-blocking variant for Tokio runtimes so slow DNS never stalls HTTP workers or cancel polling.
pub async fn candidate_ip_url_async(url: &str, mirrors: Option<&MirrorTable>) -> Option<IpCandidate> {
    let now = Instant::now();
    let parsed = reqwest::Url::parse(url).ok()?;
    if parsed.scheme() != "https"
        || parsed.port().is_some_and(|port| port != 443)
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    if !is_official_mirror_host(&host, mirrors) || is_fallen_back_at(&host, now) {
        return None;
    }
    let ips = resolve_ipv4_async(&host).await;
    let Some(&ip) = ips.first() else {
        record_fallback_for(&host, FALLBACK_TTL, now);
        return None;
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
    now: Instant,
    resolver: impl FnOnce(&str) -> Vec<Ipv4Addr>,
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
    if !is_official_mirror_host(&host, mirrors) || is_fallen_back_at(&host, now) {
        return None;
    }
    let ips = resolver(&host);
    let Some(&ip) = ips.first() else {
        record_fallback_for(&host, FALLBACK_TTL, now);
        return None;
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
            Instant::now(),
            |host| {
                assert_eq!(host, "gizlet.cc");
                vec![ip]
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
        let now = Instant::now();
        assert!(candidate_ip_url_with("https://gizlet.io/api/v1/os/releases/latest", None, now, resolver).is_none());
        assert!(candidate_ip_url_with("https://dl.gizway.com/assets/releases/v1.0.0/a.img.gz", None, now, resolver).is_none());
        assert!(candidate_ip_url_with("https://gizlet.cc:8443/api/v1/featured", None, now, resolver).is_none());
        assert!(candidate_ip_url_with("http://gizlet.cc/api/v1/featured", None, now, resolver).is_none());
        assert!(candidate_ip_url_with("https://user@gizlet.cc/api/v1/featured", None, now, resolver).is_none());
    }

    #[test]
    fn ipv6_only_and_fallback_cache_expire_after_ttl() {
        clear_cache();
        let base = Instant::now();
        assert!(candidate_ip_url_with("https://gizlet.cc/api/v1/featured", None, base, |_| vec![]).is_none());
        assert!(is_fallen_back_at("gizlet.cc", base + Duration::from_secs(60)));
        assert!(candidate_ip_url_with(
            "https://gizlet.cc/api/v1/featured",
            None,
            base + Duration::from_secs(300),
            |_| panic!("should stay in fallback cache"),
        )
        .is_none());
        assert!(!is_fallen_back_at("gizlet.cc", base + FALLBACK_TTL + Duration::from_secs(1)));
        let recovered = candidate_ip_url_with(
            "https://gizlet.cc/api/v1/featured",
            None,
            base + FALLBACK_TTL + Duration::from_secs(1),
            |_| vec![Ipv4Addr::new(203, 0, 113, 10)],
        );
        assert!(recovered.is_some());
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
}
