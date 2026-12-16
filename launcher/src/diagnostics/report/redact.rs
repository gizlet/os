//! Removes what identifies the device or its owner from reported text:
//! secrets in `key=value` pairs, connected SSIDs, MAC addresses and
//! MAC-derived interface names, IPv6 addresses, and public IPv4 addresses
//! (preserving private/local IPv4 addresses for LAN/Mesh debugging).

use std::net::Ipv6Addr;

pub(super) fn redact_net_ifname(name: &str) -> String {
    if (name.starts_with("wlx") || name.starts_with("enx"))
        && name.len() == 15
        && name[3..].bytes().all(|b| b.is_ascii_hexdigit())
    {
        format!("{}[REDACTED]", &name[..3])
    } else {
        name.to_string()
    }
}

/// Redacts Wi-Fi passphrases, SSIDs, passwords, tokens, MAC addresses,
/// MAC-derived interface names (`wlx`/`enx`), IPv6 addresses, and public IPv4
/// addresses (preserving private/local IPv4 ranges for LAN debugging).
pub fn redact_text(input: &str) -> String {
    input
        .split('\n')
        .map(redact_line)
        .collect::<Vec<_>>()
        .join("\n")
}

fn redact_line(line: &str) -> String {
    let mut s = line.to_string();
    for flag in ["--passphrase", "--password", "ssh-password"] {
        s = redact_after_ci(&s, flag, " [REDACTED]");
    }
    s = redact_after_ci(&s, "wpa_passphrase ", "[REDACTED]");
    s = redact_connected_network(&s);
    for key in [
        "passphrase=",
        "password=",
        "passwd=",
        "psk=",
        "wifi_pass=",
        "secret=",
        "token=",
        "ssid=",
        "essid=",
        "network_name=",
        "ssid:",
        "essid:",
        "network_name:",
    ] {
        s = redact_kv_ci(&s, key);
    }
    s = redact_mac_addresses(&s);
    s = redact_ipv6_addresses(&s);
    s = redact_mac_ifnames(&s);
    s = redact_ipv4_addresses(&s);
    s
}

/// Redacts both `Connected network: MyWiFi` and `iwctl`'s whitespace-padded
/// `Connected network     MyWiFi` while leaving blank values untouched.
fn redact_connected_network(line: &str) -> String {
    const LABEL: &str = "connected network";
    let lower = line.to_ascii_lowercase();
    let Some(pos) = lower.find(LABEL) else {
        return line.to_string();
    };
    let bytes = line.as_bytes();
    if pos > 0 && (bytes[pos - 1].is_ascii_alphanumeric() || bytes[pos - 1] == b'_') {
        return line.to_string();
    }
    let mut i = pos + LABEL.len();
    let mut saw_sep = false;
    while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
        saw_sep = true;
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b':' {
        saw_sep = true;
        i += 1;
        while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
            i += 1;
        }
    }
    if !saw_sep || i >= bytes.len() {
        return line.to_string();
    }
    format!("{}[REDACTED]", &line[..i])
}

fn redact_after_ci(line: &str, needle: &str, replacement: &str) -> String {
    let lower = line.to_ascii_lowercase();
    let needle_lower = needle.to_ascii_lowercase();
    let Some(pos) = lower.find(&needle_lower) else {
        return line.to_string();
    };
    let end = pos + needle.len();
    format!("{}{}", &line[..end], replacement)
}

fn redact_kv_ci(line: &str, key_eq: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    let key_lower = key_eq.to_ascii_lowercase();
    while let Some(pos) = rest.to_ascii_lowercase().find(&key_lower) {
        let boundary_ok =
            pos == 0 || !(rest.as_bytes()[pos - 1].is_ascii_alphanumeric() || rest.as_bytes()[pos - 1] == b'_');
        let after_key = pos + key_eq.len();
        if !boundary_ok {
            out.push_str(&rest[..after_key]);
            rest = &rest[after_key..];
            continue;
        }
        out.push_str(&rest[..after_key]);
        let mut tail = &rest[after_key..];
        // Preserve horizontal whitespace after colon-delimited keys (e.g. `ssid: HomeWiFi`).
        if key_eq.ends_with(':') {
            let ws = tail.bytes().take_while(|&b| b == b' ' || b == b'\t').count();
            out.push_str(&tail[..ws]);
            tail = &tail[ws..];
        }
        let bytes = tail.as_bytes();
        if let Some(after) = tail.strip_prefix("[REDACTED]") {
            if after.is_empty()
                || matches!(after.as_bytes()[0], b' ' | b'\t' | b',' | b';' | b')' | b']')
            {
                out.push_str("[REDACTED]");
                rest = after;
                continue;
            }
        }
        if let Some(&quote) = bytes.first().filter(|&&b| b == b'"' || b == b'\'') {
            // Quoted value (e.g. ssid="My Home WiFi", password="one two three"):
            // scan through the matching unescaped closing quote (or end of line).
            let mut i = 1;
            let mut escaped = false;
            while i < bytes.len() {
                let b = bytes[i];
                if escaped {
                    escaped = false;
                } else if b == b'\\' {
                    escaped = true;
                } else if b == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            out.push(quote as char);
            out.push_str("[REDACTED]");
            if i <= bytes.len() && bytes.get(i.saturating_sub(1)) == Some(&quote) && i > 1 {
                out.push(quote as char);
            }
            rest = &tail[i..];
        } else {
            // Unquoted value: conservatively redact through `,` / `;` / `)` / `]`
            // or whitespace followed by the next `key=` token (or end of line),
            // so spaces/punctuation inside SSIDs or passwords are never leaked.
            out.push_str("[REDACTED]");
            let val_end = find_unquoted_secret_end(tail);
            rest = &tail[val_end..];
        }
    }
    out.push_str(rest);
    out
}

fn find_unquoted_secret_end(tail: &str) -> usize {
    let bytes = tail.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b')' || b == b']' {
            return i;
        }
        if b == b',' || b == b';' || b.is_ascii_whitespace() {
            let mut j = i + usize::from(b == b',' || b == b';');
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            // Stop before a subsequent `key=value` pair, comma/semicolon-separated `key: value`
            // pair (e.g. `iwd`'s `ssid: HomeWiFi, bss: ...`), or end-of-line punctuation.
            let mut k = j;
            while k < bytes.len()
                && (bytes[k].is_ascii_alphanumeric() || bytes[k] == b'_' || bytes[k] == b'-')
            {
                k += 1;
            }
            let is_delim = b == b',' || b == b';';
            let next_is_kv =
                k > j && (bytes.get(k) == Some(&b'=') || (is_delim && bytes.get(k) == Some(&b':')));
            if next_is_kv || (is_delim && j == bytes.len()) {
                return i;
            }
            i = j.max(i + 1);
            continue;
        }
        i += 1;
    }
    bytes.len()
}

fn redact_mac_ifnames(line: &str) -> String {
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while i < bytes.len() {
        let boundary = i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
        if boundary
            && i + 15 <= bytes.len()
            && (&bytes[i..i + 3] == b"wlx" || &bytes[i..i + 3] == b"enx")
            && bytes[i + 3..i + 15].iter().all(|b| b.is_ascii_hexdigit())
            && (i + 15 == bytes.len()
                || !(bytes[i + 15].is_ascii_alphanumeric() || bytes[i + 15] == b'_'))
        {
            out.push_str(&line[i..i + 3]);
            out.push_str("[REDACTED]");
            i += 15;
            continue;
        }
        let ch = line[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn redact_mac_addresses(line: &str) -> String {
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while i < bytes.len() {
        if i + 17 <= bytes.len() && is_mac_at(bytes, i) {
            let prev_ok = i == 0 || !(bytes[i - 1].is_ascii_hexdigit() || bytes[i - 1] == b':');
            let next_ok =
                i + 17 == bytes.len() || !(bytes[i + 17].is_ascii_hexdigit() || bytes[i + 17] == b':');
            if prev_ok && next_ok {
                out.push_str("[REDACTED_MAC]");
                i += 17;
                continue;
            }
        }
        let ch = line[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn is_mac_at(b: &[u8], i: usize) -> bool {
    let sep = b[i + 2];
    if sep != b':' && sep != b'-' {
        return false;
    }
    for group in 0..6 {
        let g = i + group * 3;
        if !b[g].is_ascii_hexdigit() || !b[g + 1].is_ascii_hexdigit() {
            return false;
        }
        if group < 5 && b[g + 2] != sep {
            return false;
        }
    }
    true
}

fn redact_ipv6_addresses(line: &str) -> String {
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while i < bytes.len() {
        let prev_ok = i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b':' || bytes[i - 1] == b'_');
        if prev_ok && (bytes[i].is_ascii_hexdigit() || bytes[i] == b':') {
            if let Some(len) = match_ipv6_at(bytes, i) {
                out.push_str("[REDACTED_IPV6]");
                i += len;
                continue;
            }
        }
        let ch = line[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn match_ipv6_at(b: &[u8], start: usize) -> Option<usize> {
    let mut i = start;
    let mut colons = 0usize;
    while i < b.len() && (b[i].is_ascii_hexdigit() || b[i] == b':' || b[i] == b'.') {
        if b[i] == b':' {
            colons += 1;
        }
        i += 1;
    }
    while i > start && b[i - 1] == b'.' {
        i -= 1;
    }
    if colons < 2 || i - start < 2 {
        return None;
    }
    let base = std::str::from_utf8(&b[start..i]).ok()?;
    let mut end = i;

    // Optional zone/scope identifier like %wlan0
    if end < b.len() && b[end] == b'%' {
        let z_start = end + 1;
        let mut z = z_start;
        while z < b.len()
            && (b[z].is_ascii_alphanumeric() || b[z] == b'.' || b[z] == b'_' || b[z] == b'-')
        {
            z += 1;
        }
        if z > z_start {
            end = z;
        }
    }

    // Optional CIDR prefix length like /64
    let mut has_prefix_len = false;
    if end < b.len() && b[end] == b'/' {
        let p_start = end + 1;
        let mut p = p_start;
        while p < b.len() && b[p].is_ascii_digit() && p - p_start < 3 {
            p += 1;
        }
        if p > p_start {
            if let Ok(prefix) = std::str::from_utf8(&b[p_start..p]).ok()?.parse::<u8>() {
                if prefix <= 128 {
                    end = p;
                    has_prefix_len = true;
                }
            }
        }
    }

    let next_ok = end == b.len()
        || !(b[end].is_ascii_alphanumeric() || b[end] == b':' || b[end] == b'_');
    if !next_ok {
        return None;
    }
    // Keep bare `::` (e.g. `[::]:22` wildcard bind) unless given a CIDR prefix like `::/0`.
    if base == "::" && !has_prefix_len {
        return None;
    }
    base.parse::<Ipv6Addr>().ok()?;
    Some(end - start)
}

fn is_private_or_local_ipv4([a, b, c, d]: [u8; 4]) -> bool {
    (a == 0 && b == 0 && c == 0 && d == 0)
        || a == 10
        || (a == 100 && (64..=127).contains(&b))
        || a == 127
        || (a == 169 && b == 254)
        || (a == 172 && (16..=31).contains(&b))
        || (a == 192 && b == 168)
}

fn redact_ipv4_addresses(line: &str) -> String {
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while i < bytes.len() {
        let prev_ok = i == 0 || !(bytes[i - 1].is_ascii_digit() || bytes[i - 1] == b'.');
        if prev_ok && bytes[i].is_ascii_digit() {
            if let Some((len, octets)) = match_ipv4_at(bytes, i) {
                if is_private_or_local_ipv4(octets) {
                    out.push_str(&line[i..i + len]);
                } else {
                    out.push_str("[REDACTED_IP]");
                }
                i += len;
                continue;
            }
        }
        let ch = line[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn match_ipv4_at(b: &[u8], start: usize) -> Option<(usize, [u8; 4])> {
    let mut i = start;
    let mut octets = [0u8; 4];
    for oct in 0..4 {
        let num_start = i;
        while i < b.len() && b[i].is_ascii_digit() && i - num_start < 3 {
            i += 1;
        }
        if i == num_start {
            return None;
        }
        let val: u16 = std::str::from_utf8(&b[num_start..i]).ok()?.parse().ok()?;
        if val > 255 {
            return None;
        }
        octets[oct] = val as u8;
        if oct < 3 {
            if i >= b.len() || b[i] != b'.' {
                return None;
            }
            i += 1;
        }
    }
    // Optional CIDR suffix like /24
    if i < b.len() && b[i] == b'/' {
        let cidr_start = i + 1;
        let mut j = cidr_start;
        while j < b.len() && b[j].is_ascii_digit() && j - cidr_start < 2 {
            j += 1;
        }
        if j > cidr_start {
            if let Ok(prefix) = std::str::from_utf8(&b[cidr_start..j])
                .ok()
                .and_then(|s| s.parse::<u8>().ok())
                .ok_or(())
            {
                if prefix <= 32 {
                    i = j;
                }
            }
        }
    }
    if i < b.len() && (b[i].is_ascii_digit() || b[i] == b'.') {
        return None;
    }
    Some((i - start, octets))
}
