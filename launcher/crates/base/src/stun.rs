//! Lightweight RFC 5389 STUN client for discovering the device's public UDP endpoint.
//!
//! Sends standard 20-byte Binding Requests in parallel to a small list of public
//! STUN servers (Chinese mainland and global) and returns the first valid
//! `XOR-MAPPED-ADDRESS` / `MAPPED-ADDRESS` response.

use ring::rand::{SecureRandom, SystemRandom};
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6, ToSocketAddrs, UdpSocket};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

/// Optional comma-separated `host:port` override for offline/test environments.
pub const STUN_SERVERS_ENV: &str = "GIZLET_STUN_SERVERS";

/// Default public STUN servers raced in parallel: four mainland-China servers
/// plus Cloudflare's global Anycast STUN.
pub const DEFAULT_SERVERS: [&str; 5] = [
    "stun.miwifi.com:3478",
    "stun.chat.bilibili.com:3478",
    "stun.hitv.com:3478",
    "stun.qq.com:3478",
    "stun.cloudflare.com:3478",
];

const MAX_SERVERS: usize = 8;
const BINDING_REQUEST: u16 = 0x0001;
const BINDING_SUCCESS_RESPONSE: u16 = 0x0101;
const MAGIC_COOKIE: u32 = 0x2112_A442;
const ATTR_MAPPED_ADDRESS: u16 = 0x0001;
const ATTR_XOR_MAPPED_ADDRESS: u16 = 0x0020;
const FAMILY_IPV4: u8 = 0x01;
const FAMILY_IPV6: u8 = 0x02;
const RETRANSMIT_INTERVAL: Duration = Duration::from_millis(500);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProbeResult {
    pub endpoint: SocketAddr,
    pub server: String,
}

/// Returns the effective STUN server list (`GIZLET_STUN_SERVERS` when set, else [`DEFAULT_SERVERS`]).
pub fn configured_servers() -> Vec<String> {
    if let Ok(raw) = std::env::var(STUN_SERVERS_ENV) {
        return parse_server_list(&raw);
    }
    DEFAULT_SERVERS.iter().map(|s| (*s).to_owned()).collect()
}

fn parse_server_list(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for item in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        if out.len() >= MAX_SERVERS {
            break;
        }
        if is_valid_host_port(item) && !out.iter().any(|existing: &String| existing == item) {
            out.push(item.to_owned());
        }
    }
    out
}

fn is_valid_host_port(input: &str) -> bool {
    if input.is_empty() || input.len() > 260 || input.bytes().any(|b| b <= 0x20 || b >= 0x7f) {
        return false;
    }
    let (host, port_str) = if let Some(rest) = input.strip_prefix('[') {
        let Some((addr, tail)) = rest.split_once(']') else { return false };
        let Some(port) = tail.strip_prefix(':') else { return false };
        if addr.parse::<Ipv6Addr>().is_err() {
            return false;
        }
        (addr, port)
    } else {
        let Some((host, port)) = input.rsplit_once(':') else { return false };
        if host.is_empty() || host.contains(':') {
            return false;
        }
        (host, port)
    };
    let _ = host;
    if port_str.is_empty() || !port_str.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    port_str.parse::<u16>().is_ok_and(|p| p != 0)
}

/// Races all configured STUN servers in parallel and returns the first response
/// whose IP satisfies `is_preferred` (for example, maps to a known RIR region),
/// or falls back to the first usable public endpoint if none satisfies it.
pub fn probe(timeout: Duration, is_preferred: impl Fn(IpAddr) -> bool + Copy + Send + 'static) -> Option<ProbeResult> {
    let servers = configured_servers();
    probe_servers(&servers, timeout, is_preferred)
}

pub fn probe_servers(
    servers: &[String],
    timeout: Duration,
    is_preferred: impl Fn(IpAddr) -> bool + Copy + Send + 'static,
) -> Option<ProbeResult> {
    if servers.is_empty() {
        return None;
    }
    let deadline = Instant::now() + timeout;
    let (tx, rx) = mpsc::channel::<Option<ProbeResult>>();
    let count = servers.len().min(MAX_SERVERS);

    for server in servers.iter().take(count) {
        let tx = tx.clone();
        let server = server.clone();
        thread::spawn(move || {
            let res = probe_one(&server, deadline);
            let _ = tx.send(res);
        });
    }
    drop(tx);

    let mut fallback: Option<ProbeResult> = None;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match rx.recv_timeout(remaining) {
            Ok(Some(res)) => {
                if is_preferred(res.endpoint.ip()) {
                    return Some(res);
                }
                if fallback.is_none() {
                    fallback = Some(res);
                }
            }
            Ok(None) => {}
            Err(mpsc::RecvTimeoutError::Disconnected | mpsc::RecvTimeoutError::Timeout) => break,
        }
    }
    fallback
}

fn probe_one(server: &str, deadline: Instant) -> Option<ProbeResult> {
    if Instant::now() >= deadline {
        return None;
    }
    let addrs = select_probe_targets(server.to_socket_addrs().ok()?.collect());
    if addrs.is_empty() {
        return None;
    }

    for target in addrs {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        if let Some(endpoint) = query_addr(target, deadline) {
            return Some(ProbeResult {
                endpoint,
                server: server.to_owned(),
            });
        }
    }
    None
}

/// Limits resolved STUN targets to at most two addresses while preserving both
/// IPv4 and IPv6 when available (preferring IPv4 first, then IPv6 so IPv6-only
/// networks still reach dual-stack STUN servers with multiple A records).
fn select_probe_targets(addrs: Vec<SocketAddr>) -> Vec<SocketAddr> {
    let mut v4 = Vec::new();
    let mut v6 = Vec::new();
    for addr in addrs {
        if addr.is_ipv4() {
            if !v4.contains(&addr) {
                v4.push(addr);
            }
        } else if !v6.contains(&addr) {
            v6.push(addr);
        }
    }
    match (v4.first().copied(), v6.first().copied()) {
        (Some(a4), Some(a6)) => vec![a4, a6],
        (Some(_), None) => v4.into_iter().take(2).collect(),
        (None, Some(_)) => v6.into_iter().take(2).collect(),
        (None, None) => Vec::new(),
    }
}

fn query_addr(target: SocketAddr, deadline: Instant) -> Option<SocketAddr> {
    let bind_addr: SocketAddr = match target {
        SocketAddr::V4(_) => SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)),
        SocketAddr::V6(_) => SocketAddr::V6(SocketAddrV6::new(Ipv6Addr::UNSPECIFIED, 0, 0, 0)),
    };
    let sock = UdpSocket::bind(bind_addr).ok()?;
    sock.connect(target).ok()?;

    let txid = random_txid();
    let req = build_binding_request(txid);
    let mut buf = [0u8; 512];

    for _attempt in 0..3 {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        if let Err(err) = sock.send(&req) {
            if is_hard_socket_error(&err) {
                return None;
            }
            continue;
        }
        let step_deadline = (now + RETRANSMIT_INTERVAL).min(deadline);
        loop {
            let wait = step_deadline.saturating_duration_since(Instant::now());
            if wait.is_zero() {
                break;
            }
            let _ = sock.set_read_timeout(Some(wait));
            match sock.recv(&mut buf) {
                Ok(n) => {
                    if let Some(mapped) = parse_binding_response(&buf[..n], &txid) {
                        if is_usable_public_ip(mapped.ip()) && mapped.port() != 0 {
                            return Some(mapped);
                        }
                    }
                }
                Err(err) if matches!(err.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {
                    break;
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => return None,
            }
        }
    }
    None
}

fn is_hard_socket_error(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::ConnectionRefused
            | io::ErrorKind::PermissionDenied
            | io::ErrorKind::AddrNotAvailable
            | io::ErrorKind::NetworkUnreachable
            | io::ErrorKind::HostUnreachable
    )
}

fn random_txid() -> [u8; 12] {
    let mut txid = [0u8; 12];
    if SystemRandom::new().fill(&mut txid).is_err() {
        // Extremely unlikely fallback so we never panic on RNG failure.
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0u128, |d| d.as_nanos());
        txid.copy_from_slice(&nanos.to_le_bytes()[..12]);
    }
    txid
}

pub(crate) fn build_binding_request(txid: [u8; 12]) -> [u8; 20] {
    let mut pkt = [0u8; 20];
    pkt[0..2].copy_from_slice(&BINDING_REQUEST.to_be_bytes());
    pkt[2..4].copy_from_slice(&0u16.to_be_bytes());
    pkt[4..8].copy_from_slice(&MAGIC_COOKIE.to_be_bytes());
    pkt[8..20].copy_from_slice(&txid);
    pkt
}

pub(crate) fn parse_binding_response(packet: &[u8], expected_txid: &[u8; 12]) -> Option<SocketAddr> {
    if packet.len() < 20 {
        return None;
    }
    let msg_type = u16::from_be_bytes([packet[0], packet[1]]);
    if msg_type != BINDING_SUCCESS_RESPONSE {
        return None;
    }
    let msg_len = u16::from_be_bytes([packet[2], packet[3]]) as usize;
    if msg_len % 4 != 0 || 20 + msg_len > packet.len() {
        return None;
    }
    let cookie = u32::from_be_bytes([packet[4], packet[5], packet[6], packet[7]]);
    if cookie != MAGIC_COOKIE {
        return None;
    }
    if &packet[8..20] != expected_txid {
        return None;
    }

    let mut pos = 20usize;
    let end = 20 + msg_len;
    let mut fallback: Option<SocketAddr> = None;

    while pos + 4 <= end {
        let attr_type = u16::from_be_bytes([packet[pos], packet[pos + 1]]);
        let attr_len = u16::from_be_bytes([packet[pos + 2], packet[pos + 3]]) as usize;
        pos += 4;
        if pos + attr_len > end {
            return None;
        }
        let val = &packet[pos..pos + attr_len];
        match attr_type {
            ATTR_XOR_MAPPED_ADDRESS => {
                if let Some(addr) = parse_addr_attr(val, Some(expected_txid)) {
                    return Some(addr);
                }
            }
            ATTR_MAPPED_ADDRESS => {
                if fallback.is_none() {
                    fallback = parse_addr_attr(val, None);
                }
            }
            _ => {}
        }
        // RFC 5389 attributes are padded to a 4-byte boundary.
        let padded = (attr_len + 3) & !3;
        pos = pos.checked_add(padded)?;
    }

    fallback
}

fn parse_addr_attr(val: &[u8], xor_txid: Option<&[u8; 12]>) -> Option<SocketAddr> {
    if val.len() < 4 {
        return None;
    }
    let family = val[1];
    let raw_port = u16::from_be_bytes([val[2], val[3]]);
    let port = match xor_txid {
        Some(_) => raw_port ^ ((MAGIC_COOKIE >> 16) as u16),
        None => raw_port,
    };
    if port == 0 {
        return None;
    }
    match family {
        FAMILY_IPV4 => {
            if val.len() != 8 {
                return None;
            }
            let raw_ip = u32::from_be_bytes([val[4], val[5], val[6], val[7]]);
            let ip = match xor_txid {
                Some(_) => Ipv4Addr::from(raw_ip ^ MAGIC_COOKIE),
                None => Ipv4Addr::from(raw_ip),
            };
            Some(SocketAddr::V4(SocketAddrV4::new(ip, port)))
        }
        FAMILY_IPV6 => {
            if val.len() != 20 {
                return None;
            }
            let mut octets = [0u8; 16];
            octets.copy_from_slice(&val[4..20]);
            if let Some(txid) = xor_txid {
                let cookie_bytes = MAGIC_COOKIE.to_be_bytes();
                for i in 0..4 {
                    octets[i] ^= cookie_bytes[i];
                }
                for i in 0..12 {
                    octets[4 + i] ^= txid[i];
                }
            }
            let v6 = Ipv6Addr::from(octets);
            if let Some(v4) = v6.to_ipv4_mapped() {
                Some(SocketAddr::V4(SocketAddrV4::new(v4, port)))
            } else {
                Some(SocketAddr::V6(SocketAddrV6::new(v6, port, 0, 0)))
            }
        }
        _ => None,
    }
}

pub(crate) fn is_usable_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            !(v4.is_unspecified()
                || v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_multicast()
                || v4.is_broadcast()
                || o[0] >= 224
                || (o[0] == 100 && (64..=127).contains(&o[1])))
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_usable_public_ip(IpAddr::V4(v4));
            }
            let seg0 = v6.segments()[0];
            !(v6.is_unspecified()
                || v6.is_loopback()
                || v6.is_multicast()
                || (seg0 & 0xffc0) == 0xfe80 // link-local fe80::/10
                || (seg0 & 0xfe00) == 0xfc00) // ULA fc00::/7
        }
    }
}

/// Builds an RFC 5389 Binding Success Response containing `XOR-MAPPED-ADDRESS`.
/// Useful for unit and integration tests.
pub fn build_binding_response(txid: [u8; 12], mapped: SocketAddr) -> Vec<u8> {
    let mut attr = Vec::new();
    match mapped {
        SocketAddr::V4(v4) => {
            attr.extend_from_slice(&ATTR_XOR_MAPPED_ADDRESS.to_be_bytes());
            attr.extend_from_slice(&8u16.to_be_bytes());
            attr.push(0);
            attr.push(FAMILY_IPV4);
            let xport = v4.port() ^ ((MAGIC_COOKIE >> 16) as u16);
            attr.extend_from_slice(&xport.to_be_bytes());
            let xip = u32::from(*v4.ip()) ^ MAGIC_COOKIE;
            attr.extend_from_slice(&xip.to_be_bytes());
        }
        SocketAddr::V6(v6) => {
            attr.extend_from_slice(&ATTR_XOR_MAPPED_ADDRESS.to_be_bytes());
            attr.extend_from_slice(&20u16.to_be_bytes());
            attr.push(0);
            attr.push(FAMILY_IPV6);
            let xport = v6.port() ^ ((MAGIC_COOKIE >> 16) as u16);
            attr.extend_from_slice(&xport.to_be_bytes());
            let mut octets = v6.ip().octets();
            let cookie_bytes = MAGIC_COOKIE.to_be_bytes();
            for i in 0..4 {
                octets[i] ^= cookie_bytes[i];
            }
            for i in 0..12 {
                octets[4 + i] ^= txid[i];
            }
            attr.extend_from_slice(&octets);
        }
    }
    let mut pkt = Vec::with_capacity(20 + attr.len());
    pkt.extend_from_slice(&BINDING_SUCCESS_RESPONSE.to_be_bytes());
    pkt.extend_from_slice(&(attr.len() as u16).to_be_bytes());
    pkt.extend_from_slice(&MAGIC_COOKIE.to_be_bytes());
    pkt.extend_from_slice(&txid);
    pkt.extend_from_slice(&attr);
    pkt
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_rfc5389_xor_mapped_ipv4_and_ipv6() {
        let txid = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
        let v4: SocketAddr = "114.114.114.114:54321".parse().unwrap();
        let resp4 = build_binding_response(txid, v4);
        assert_eq!(parse_binding_response(&resp4, &txid), Some(v4));

        let v6: SocketAddr = "[2400:3200::1]:42310".parse().unwrap();
        let resp6 = build_binding_response(txid, v6);
        assert_eq!(parse_binding_response(&resp6, &txid), Some(v6));

        // Mismatched transaction ID must be rejected.
        let wrong_txid = [9u8; 12];
        assert_eq!(parse_binding_response(&resp4, &wrong_txid), None);
        // Truncated packet must be rejected.
        assert_eq!(parse_binding_response(&resp4[..19], &txid), None);
    }

    #[test]
    fn falls_back_to_mapped_address_when_xor_mapped_is_absent() {
        let txid = [0xaa; 12];
        let mut pkt = Vec::new();
        pkt.extend_from_slice(&BINDING_SUCCESS_RESPONSE.to_be_bytes());
        pkt.extend_from_slice(&12u16.to_be_bytes());
        pkt.extend_from_slice(&MAGIC_COOKIE.to_be_bytes());
        pkt.extend_from_slice(&txid);
        pkt.extend_from_slice(&ATTR_MAPPED_ADDRESS.to_be_bytes());
        pkt.extend_from_slice(&8u16.to_be_bytes());
        pkt.extend_from_slice(&[0, FAMILY_IPV4]);
        pkt.extend_from_slice(&34567u16.to_be_bytes());
        pkt.extend_from_slice(&[202, 12, 27, 33]);
        assert_eq!(
            parse_binding_response(&pkt, &txid),
            Some("202.12.27.33:34567".parse().unwrap())
        );
    }

    #[test]
    fn races_mock_stun_servers_and_returns_first_classified_endpoint() {
        let fast = UdpSocket::bind("127.0.0.1:0").unwrap();
        let fast_addr = fast.local_addr().unwrap();
        let slow = UdpSocket::bind("127.0.0.1:0").unwrap();
        let slow_addr = slow.local_addr().unwrap();

        let fast_target: SocketAddr = "202.12.27.33:51234".parse().unwrap();
        thread::spawn(move || {
            let mut buf = [0u8; 64];
            let _ = fast.set_read_timeout(Some(Duration::from_secs(3)));
            if let Ok((n, from)) = fast.recv_from(&mut buf) {
                if n >= 20 {
                    let mut txid = [0u8; 12];
                    txid.copy_from_slice(&buf[8..20]);
                    let resp = build_binding_response(txid, fast_target);
                    let _ = fast.send_to(&resp, from);
                }
            }
        });
        thread::spawn(move || {
            let mut buf = [0u8; 64];
            let _ = slow.set_read_timeout(Some(Duration::from_secs(3)));
            if let Ok((n, from)) = slow.recv_from(&mut buf) {
                thread::sleep(Duration::from_millis(600));
                if n >= 20 {
                    let mut txid = [0u8; 12];
                    txid.copy_from_slice(&buf[8..20]);
                    let resp = build_binding_response(txid, "114.114.114.114:50000".parse().unwrap());
                    let _ = slow.send_to(&resp, from);
                }
            }
        });

        let servers = vec![slow_addr.to_string(), fast_addr.to_string()];
        let start = Instant::now();
        let result = probe_servers(&servers, Duration::from_secs(3), |_| true).unwrap();
        assert_eq!(result.endpoint, fast_target);
        assert_eq!(result.server, fast_addr.to_string());
        assert!(start.elapsed() < Duration::from_millis(500), "did not return promptly");
    }

    #[test]
    fn parses_override_server_lists_safely() {
        assert_eq!(
            parse_server_list("127.0.0.1:3478, [::1]:3478, stun.miwifi.com:3478, bad, :3478, a:0"),
            vec!["127.0.0.1:3478", "[::1]:3478", "stun.miwifi.com:3478"]
        );
        assert!(parse_server_list("none").is_empty());
    }

    #[test]
    fn select_probe_targets_preserves_ipv6_fallback_with_multiple_a_records() {
        let v4_a: SocketAddr = "198.51.100.1:3478".parse().unwrap();
        let v4_b: SocketAddr = "198.51.100.2:3478".parse().unwrap();
        let v4_c: SocketAddr = "198.51.100.3:3478".parse().unwrap();
        let v6_a: SocketAddr = "[2001:db8::1]:3478".parse().unwrap();
        let v6_b: SocketAddr = "[2001:db8::2]:3478".parse().unwrap();

        assert_eq!(select_probe_targets(vec![v4_a, v4_b, v6_a]), vec![v4_a, v6_a]);
        assert_eq!(select_probe_targets(vec![v6_a, v4_a, v4_b]), vec![v4_a, v6_a]);
        assert_eq!(select_probe_targets(vec![v4_a, v4_b, v4_c]), vec![v4_a, v4_b]);
        assert_eq!(select_probe_targets(vec![v6_a, v6_b]), vec![v6_a, v6_b]);
        assert!(select_probe_targets(Vec::new()).is_empty());
    }
}
