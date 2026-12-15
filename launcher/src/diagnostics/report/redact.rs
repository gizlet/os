//! Removes what identifies the device or its owner from reported text:
//! secrets in `key=value` pairs, MAC addresses and MAC-derived interface
//! names, and IPv4 addresses.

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
/// MAC-derived interface names (`wlx`/`enx`), and IPv4 addresses.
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
    for prefix in ["wpa_passphrase ", "Connected network: ", "Connected network : "] {
        s = redact_after_ci(&s, prefix, "[REDACTED]");
    }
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
    ] {
        s = redact_kv_ci(&s, key);
    }
    s = redact_mac_ifnames(&s);
    s = redact_mac_addresses(&s);
    s = redact_ipv4_addresses(&s);
    s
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
        let tail = &rest[after_key..];
        let bytes = tail.as_bytes();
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
            // Stop before a subsequent `key=value` pair (or end-of-line punctuation).
            let mut k = j;
            while k < bytes.len()
                && (bytes[k].is_ascii_alphanumeric() || bytes[k] == b'_' || bytes[k] == b'-')
            {
                k += 1;
            }
            if (k > j && bytes.get(k) == Some(&b'=')) || ((b == b',' || b == b';') && j == bytes.len()) {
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

fn redact_ipv4_addresses(line: &str) -> String {
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while i < bytes.len() {
        let prev_ok = i == 0 || !(bytes[i - 1].is_ascii_digit() || bytes[i - 1] == b'.');
        if prev_ok && bytes[i].is_ascii_digit() {
            if let Some(len) = match_ipv4_at(bytes, i) {
                out.push_str("[REDACTED_IP]");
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

fn match_ipv4_at(b: &[u8], start: usize) -> Option<usize> {
    let mut i = start;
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
    Some(i - start)
}
