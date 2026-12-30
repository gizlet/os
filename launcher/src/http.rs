//! What every HTTP client of Gizlet OS has in common: its `User-Agent` and its TLS.
//!
//! `User-Agent`: `GizletOS/<ver> (<sanitized_model>; <arch>)`, e.g.
//! `GizletOS/0.12.9 (R36MAX2 1024x768; aarch64)`.

use std::sync::OnceLock;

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
}
