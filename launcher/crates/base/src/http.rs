//! What every HTTP client of Gizlet OS has in common: its `User-Agent` and its TLS.
//!
//! `User-Agent`: `GizletOS/<ver> (<sanitized_model>; <arch>)`, e.g.
//! `GizletOS/0.12.9 (R36MAX2 1024x768; aarch64)`.

use std::fmt;
use std::io::ErrorKind;
use std::net::{IpAddr, SocketAddr};
use std::sync::OnceLock;

use reqwest::dns::{Addrs, Name, Resolve, Resolving};

static USER_AGENT: OnceLock<String> = OnceLock::new();

/// Returns the cached `User-Agent` string for this Gizlet OS process.
pub fn user_agent() -> &'static str {
    USER_AGENT.get_or_init(|| {
        let release = crate::version::launcher_release_tag();
        let model = crate::machine::model();
        format_user_agent(release.as_deref(), model.as_deref(), std::env::consts::ARCH)
    })
}

/// Formats `GizletOS/<ver> (<sanitized_model>; <arch>)` from explicit components.
pub fn format_user_agent(release_tag: Option<&str>, raw_model: Option<&str>, arch: &str) -> String {
    let version = sanitize_version(release_tag);
    let model = sanitize_model(raw_model);
    let arch = sanitize_token(arch, "unknown");
    format!("GizletOS/{version} ({model}; {arch})")
}

fn sanitize_version(release_tag: Option<&str>) -> String {
    let raw = release_tag
        .map(str::trim)
        .map(|s| s.strip_prefix('v').or_else(|| s.strip_prefix('V')).unwrap_or(s))
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let pkg = env!("CARGO_PKG_VERSION").trim();
            (!pkg.is_empty()).then_some(pkg)
        })
        .unwrap_or("0.0.0-dev");
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-'))
        .take(48)
        .collect();
    if cleaned.is_empty() {
        "0.0.0-dev".to_string()
    } else {
        cleaned
    }
}

/// Strips parentheses, semicolons, non-ASCII and control characters so a device-tree
/// model like `R36MAX2 (1024x768)` becomes `R36MAX2 1024x768`.
pub fn sanitize_model(raw_model: Option<&str>) -> String {
    let Some(raw) = raw_model else {
        return "unknown".to_string();
    };
    let mut out = String::new();
    let mut prev_space = true;
    for ch in raw.chars() {
        let keep = ch.is_ascii()
            && !ch.is_ascii_control()
            && !matches!(ch, '(' | ')' | ';' | '\r' | '\n');
        if keep && !ch.is_ascii_whitespace() {
            out.push(ch);
            prev_space = false;
        } else if !prev_space {
            out.push(' ');
            prev_space = true;
        }
        if out.len() >= 64 {
            break;
        }
    }
    let trimmed = out.trim();
    if trimmed.is_empty() {
        "unknown".to_string()
    } else {
        trimmed.to_string()
    }
}

fn sanitize_token(raw: &str, fallback: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        .take(32)
        .collect();
    if cleaned.is_empty() {
        fallback.to_string()
    } else {
        cleaned
    }
}

/// TLS through ring, which builds in the build VM with no CMake, unlike
/// aws-lc. rustls deprecates it only for lacking post-quantum key exchange.
#[allow(deprecated)]
pub fn install_tls() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// Returned by [`PublicDnsResolver`] when DNS for a public hostname resolves exclusively
/// to loopback or unspecified addresses (such as hotspot DNS hijacking to `127.0.0.1`).
#[derive(Debug, Clone)]
pub struct LoopbackDnsError {
    pub host: String,
    pub addrs: Vec<IpAddr>,
}

impl fmt::Display for LoopbackDnsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DNS for {} returned loopback/unspecified address (", self.host)?;
        for (i, ip) in self.addrs.iter().enumerate() {
            if i > 0 {
                f.write_str(", ")?;
            }
            write!(f, "{ip}")?;
        }
        f.write_str(")")
    }
}

impl std::error::Error for LoopbackDnsError {}

/// Whether `ip` is a loopback or unspecified address (including IPv4-mapped IPv6)
/// that must never be accepted as a DNS answer for a public hostname.
pub fn is_blocked_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_unspecified(),
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback() || v4.is_unspecified())
        }
    }
}

/// Filters loopback and unspecified addresses from a DNS result for a non-localhost domain.
/// Preserves RFC1918 and proxy Fake-IP (`198.18.0.0/15`) addresses.
pub fn filter_public_addrs(
    host: &str,
    addrs: impl IntoIterator<Item = SocketAddr>,
) -> Result<Vec<SocketAddr>, LoopbackDnsError> {
    let mut allowed = Vec::new();
    let mut blocked = Vec::new();
    for addr in addrs {
        if is_blocked_public_ip(addr.ip()) {
            if !blocked.contains(&addr.ip()) {
                blocked.push(addr.ip());
            }
        } else {
            allowed.push(addr);
        }
    }
    if !allowed.is_empty() {
        return Ok(allowed);
    }
    if !blocked.is_empty() {
        return Err(LoopbackDnsError { host: host.to_string(), addrs: blocked });
    }
    Ok(allowed)
}

/// Shared `reqwest` DNS resolver that blocks loopback/unspecified answers for public hostnames
/// while leaving `localhost` / `*.localhost` (and IP literals, which bypass `Resolve`) untouched.
pub struct PublicDnsResolver;

impl Resolve for PublicDnsResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            let resolved = tokio::net::lookup_host((host.as_str(), 0)).await?;
            let normalized = host.trim_end_matches('.').to_ascii_lowercase();
            let addrs: Vec<SocketAddr> = if normalized == "localhost" || normalized.ends_with(".localhost") {
                resolved.collect()
            } else {
                filter_public_addrs(&host, resolved)?
            };
            if addrs.is_empty() {
                return Err(std::io::Error::new(ErrorKind::NotFound, format!("no DNS addresses for {host}")).into());
            }
            let iter: Addrs = Box::new(addrs.into_iter());
            Ok(iter)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_standard_handheld_user_agent() {
        assert_eq!(
            format_user_agent(Some("v0.12.9"), Some("R36MAX2 (1024x768)"), "aarch64"),
            "GizletOS/0.12.9 (R36MAX2 1024x768; aarch64)"
        );
        assert_eq!(
            format_user_agent(Some("v0.12.10-dev.3"), Some("GameConsole R36S"), "aarch64"),
            "GizletOS/0.12.10-dev.3 (GameConsole R36S; aarch64)"
        );
    }

    #[test]
    fn sanitizes_delimiters_control_chars_and_fallbacks() {
        assert_eq!(
            format_user_agent(None, Some("R36S;\r\n(evil)\0\t  V2"), "aarch64"),
            format!("GizletOS/{} (R36S evil V2; aarch64)", env!("CARGO_PKG_VERSION"))
        );
        assert_eq!(
            format_user_agent(Some("  "), None, ""),
            format!("GizletOS/{} (unknown; unknown)", env!("CARGO_PKG_VERSION"))
        );
        assert_eq!(sanitize_model(Some(";;;()()\r\n")), "unknown");
        assert!(sanitize_model(Some(&"A".repeat(120))).len() <= 64);
    }

    #[test]
    fn runtime_user_agent_matches_expected_prefix() {
        let ua = user_agent();
        assert!(ua.starts_with("GizletOS/"), "{ua}");
        assert!(ua.contains(';'), "{ua}");
        assert!(ua.ends_with(')'), "{ua}");
    }

    #[test]
    fn public_dns_filter_blocks_loopback_and_unspecified_only() {
        use std::net::{Ipv4Addr, Ipv6Addr};

        let blocked = [
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
            SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 0),
            SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0),
            SocketAddr::new(IpAddr::V6(Ipv4Addr::LOCALHOST.to_ipv6_mapped()), 0),
            SocketAddr::new(IpAddr::V6(Ipv4Addr::UNSPECIFIED.to_ipv6_mapped()), 0),
        ];
        let err = filter_public_addrs("gizlet.cc", blocked).unwrap_err();
        assert!(err.to_string().contains("gizlet.cc"));
        assert!(err.to_string().contains("127.0.0.1"));

        let mixed = [
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(144, 34, 144, 189)), 0),
        ];
        let kept = filter_public_addrs("gizlet.cc", mixed).unwrap();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].ip(), IpAddr::V4(Ipv4Addr::new(144, 34, 144, 189)));

        // Proxy Fake-IP (198.18.0.0/15) and RFC1918 remain allowed.
        let special = [
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 18, 0, 5)), 0),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 2)), 0),
        ];
        assert_eq!(filter_public_addrs("gizlet.cc", special).unwrap().len(), 2);
    }
}
