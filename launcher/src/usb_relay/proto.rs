//! Wire framing and status types for the Gizlet USB reverse network relay
//! (`_gizlet-usb._tcp` on port 4438, bound strictly to `usb0`).
//!
//! All integers on the wire are big-endian. Every message—including `HELLO`
//! and `HELLO_ACK`—uses the same 8-byte header:
//! `[type: u8][flags: u8][stream_id: u32][length: u16][payload: length bytes]`.

use serde::{Deserialize, Serialize};
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::Path;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const PORT: u16 = 4438;
pub const PROTOCOL_VERSION: u8 = 1;
pub const INITIAL_WINDOW: u32 = 262_144;
pub const WINDOW_UPDATE_THRESHOLD: u32 = 65_536;
pub const MAX_CHUNK: usize = 16_384;
pub const TUN_MTU: usize = 1400;
pub const TUN_ADDR_V4: Ipv4Addr = Ipv4Addr::new(10, 199, 0, 2);
pub const TUN_DNS_V4: Ipv4Addr = Ipv4Addr::new(10, 199, 0, 1);
pub const DEFAULT_IPV6_LL: &str = "fe80::2";

pub const STATUS_PATH: &str = "/run/gizlet/usb-relay.json";
pub const DNSSD_PATH: &str = "/run/systemd/dnssd/gizlet-usb.dnssd";

pub const TYPE_HELLO: u8 = 0x00;
pub const TYPE_TCP_OPEN: u8 = 0x01;
pub const TYPE_TCP_OPEN_ACK: u8 = 0x02;
pub const TYPE_TCP_DATA: u8 = 0x03;
pub const TYPE_TCP_WINDOW: u8 = 0x04;
pub const TYPE_TCP_CLOSE: u8 = 0x05;
pub const TYPE_HELLO_ACK: u8 = 0x0F;
pub const TYPE_UDP_DGRAM: u8 = 0x10;
pub const TYPE_DNS_QUERY: u8 = 0x11;
pub const TYPE_DNS_REPLY: u8 = 0x12;
pub const TYPE_PING: u8 = 0x20;
pub const TYPE_PONG: u8 = 0x21;
pub const TYPE_POLICY_UPDATE: u8 = 0x22;

pub const FLAG_FIN: u8 = 0x01;
pub const FLAG_RST: u8 = 0x02;

pub const ATYPE_IPV4: u8 = 1;
pub const ATYPE_IPV6: u8 = 4;

pub const ACK_OK: u8 = 0;
pub const ACK_ERR: u8 = 1;
pub const ACK_BLOCKED: u8 = 2;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub kind: u8,
    pub flags: u8,
    pub stream_id: u32,
    pub payload: Vec<u8>,
}

impl Frame {
    pub fn new(kind: u8, flags: u8, stream_id: u32, payload: Vec<u8>) -> Self {
        Self { kind, flags, stream_id, payload }
    }

    pub fn hello(hello: &Hello) -> io::Result<Self> {
        let payload = serde_json::to_vec(hello).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        Ok(Self::new(TYPE_HELLO, 0, 0, payload))
    }

    pub fn hello_ack(ack: &HelloAck) -> io::Result<Self> {
        let payload = serde_json::to_vec(ack).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        Ok(Self::new(TYPE_HELLO_ACK, 0, 0, payload))
    }

    pub fn tcp_open(stream_id: u32, dst: SocketAddr) -> Self {
        Self::new(TYPE_TCP_OPEN, 0, stream_id, encode_socket_addr(dst))
    }

    pub fn tcp_open_ack(stream_id: u32, status: u8) -> Self {
        Self::new(TYPE_TCP_OPEN_ACK, 0, stream_id, vec![status])
    }

    pub fn tcp_data(stream_id: u32, flags: u8, data: Vec<u8>) -> Self {
        Self::new(TYPE_TCP_DATA, flags, stream_id, data)
    }

    pub fn tcp_window(stream_id: u32, credit: u32) -> Self {
        Self::new(TYPE_TCP_WINDOW, 0, stream_id, credit.to_be_bytes().to_vec())
    }

    pub fn tcp_close(stream_id: u32, rst: bool) -> Self {
        Self::new(TYPE_TCP_CLOSE, if rst { FLAG_RST } else { FLAG_FIN }, stream_id, Vec::new())
    }

    pub fn udp_dgram(flow_id: u32, addr: SocketAddr, data: &[u8]) -> Self {
        let mut payload = encode_socket_addr(addr);
        payload.extend_from_slice(data);
        Self::new(TYPE_UDP_DGRAM, 0, flow_id, payload)
    }

    pub fn dns_query(req_id: u32, wire: Vec<u8>) -> Self {
        Self::new(TYPE_DNS_QUERY, 0, req_id, wire)
    }

    pub fn dns_reply(req_id: u32, wire: Vec<u8>) -> Self {
        Self::new(TYPE_DNS_REPLY, 0, req_id, wire)
    }

    pub fn ping(seq: u32) -> Self {
        Self::new(TYPE_PING, 0, seq, Vec::new())
    }

    pub fn pong(seq: u32) -> Self {
        Self::new(TYPE_PONG, 0, seq, Vec::new())
    }

    pub fn policy_update(share_internet: bool) -> io::Result<Self> {
        Self::policy_update_with_gamepad(share_internet, None)
    }

    pub fn policy_update_with_gamepad(share_internet: bool, gamepad_mode: Option<bool>) -> io::Result<Self> {
        let payload = serde_json::to_vec(&PolicyUpdate { share_internet, gamepad_mode })
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        Ok(Self::new(TYPE_POLICY_UPDATE, 0, 0, payload))
    }

    pub async fn read_async<R: AsyncRead + Unpin>(reader: &mut R) -> io::Result<Self> {
        let mut hdr = [0u8; 8];
        reader.read_exact(&mut hdr).await?;
        let kind = hdr[0];
        let flags = hdr[1];
        let stream_id = u32::from_be_bytes([hdr[2], hdr[3], hdr[4], hdr[5]]);
        let len = u16::from_be_bytes([hdr[6], hdr[7]]) as usize;
        let mut payload = vec![0u8; len];
        if len > 0 {
            reader.read_exact(&mut payload).await?;
        }
        Ok(Self { kind, flags, stream_id, payload })
    }

    pub async fn write_async<W: AsyncWrite + Unpin>(&self, writer: &mut W) -> io::Result<()> {
        if self.payload.len() > u16::MAX as usize {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "relay frame payload exceeds 65535 bytes"));
        }
        let mut hdr = [0u8; 8];
        hdr[0] = self.kind;
        hdr[1] = self.flags;
        hdr[2..6].copy_from_slice(&self.stream_id.to_be_bytes());
        hdr[6..8].copy_from_slice(&(self.payload.len() as u16).to_be_bytes());
        writer.write_all(&hdr).await?;
        if !self.payload.is_empty() {
            writer.write_all(&self.payload).await?;
        }
        Ok(())
    }
}

pub fn encode_socket_addr(addr: SocketAddr) -> Vec<u8> {
    match addr {
        SocketAddr::V4(v4) => {
            let mut out = Vec::with_capacity(7);
            out.push(ATYPE_IPV4);
            out.extend_from_slice(&v4.ip().octets());
            out.extend_from_slice(&v4.port().to_be_bytes());
            out
        }
        SocketAddr::V6(v6) => {
            let mut out = Vec::with_capacity(19);
            out.push(ATYPE_IPV6);
            out.extend_from_slice(&v6.ip().octets());
            out.extend_from_slice(&v6.port().to_be_bytes());
            out
        }
    }
}

pub fn decode_socket_addr(buf: &[u8]) -> Option<(SocketAddr, usize)> {
    let atype = *buf.first()?;
    match atype {
        ATYPE_IPV4 if buf.len() >= 7 => {
            let ip = Ipv4Addr::new(buf[1], buf[2], buf[3], buf[4]);
            let port = u16::from_be_bytes([buf[5], buf[6]]);
            Some((SocketAddr::new(IpAddr::V4(ip), port), 7))
        }
        ATYPE_IPV6 if buf.len() >= 19 => {
            let mut octets = [0u8; 16];
            octets.copy_from_slice(&buf[1..17]);
            let ip = Ipv6Addr::from(octets);
            let port = u16::from_be_bytes([buf[17], buf[18]]);
            Some((SocketAddr::new(IpAddr::V6(ip), port), 19))
        }
        _ => None,
    }
}

/// Returns true if a destination address must never be reached through the
/// computer's relay (loopback, unspecified, and link-local ranges).
pub fn is_blocked_target(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_unspecified() || v4.is_link_local(),
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || (v6.segments()[0] & 0xffc0) == 0xfe80
                || v6.to_ipv4_mapped().is_some_and(|v4| is_blocked_target(IpAddr::V4(v4)))
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub v: u8,
    pub host: String,
    pub os: String,
    pub share_internet: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelloAck {
    pub v: u8,
    pub hostname: String,
    pub model: String,
    pub signed_in: bool,
    #[serde(default)]
    pub key_prefix: String,
    #[serde(default)]
    pub ipv4: Option<String>,
    #[serde(default)]
    pub ipv6_ll: Option<String>,
    #[serde(default)]
    pub gamepad_available: bool,
    #[serde(default)]
    pub gamepad_active: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyUpdate {
    pub share_internet: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gamepad_mode: Option<bool>,
}

/// Live runtime status written by `gizlet usb-relay serve` to `/run/gizlet/usb-relay.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayStatus {
    pub connected: bool,
    pub host: String,
    pub os: String,
    pub sharing: bool,
    #[serde(default)]
    pub peer_ip: Option<String>,
    #[serde(default)]
    pub rx_bytes: u64,
    #[serde(default)]
    pub tx_bytes: u64,
    #[serde(default)]
    pub gamepad_available: bool,
    #[serde(default)]
    pub gamepad_active: bool,
}

impl RelayStatus {
    pub fn read_from(path: &Path) -> Option<Self> {
        let bytes = std::fs::read(path).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    pub fn write_to(&self, path: &Path) -> io::Result<()> {
        let bytes = serde_json::to_vec(self).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        crate::write_readable(path, &bytes)
    }
}

/// Builds `/run/systemd/dnssd/gizlet-usb.dnssd` announcing `_gizlet-usb._tcp`.
pub fn dnssd_service(model: &str, signed_in: bool, key_prefix: &str) -> String {
    let clean_model: String = model
        .chars()
        .filter(|c| !c.is_control() && *c != ' ' && *c != '=')
        .take(32)
        .collect();
    let m = if clean_model.is_empty() { "handheld".to_string() } else { clean_model };
    let s = if signed_in { "1" } else { "0" };
    let k: String = key_prefix
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .take(16)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    format!("[Service]\nName=%H\nType=_gizlet-usb._tcp\nPort={PORT}\nTxtText=v={PROTOCOL_VERSION} m={m} s={s} k={k}\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn frame_roundtrip_and_socket_addr_encoding() {
        let hello = Hello {
            v: PROTOCOL_VERSION,
            host: "Test Mac".into(),
            os: "macos".into(),
            share_internet: true,
        };
        let f1 = Frame::hello(&hello).unwrap();
        let addr4: SocketAddr = "93.184.216.34:443".parse().unwrap();
        let f2 = Frame::tcp_open(42, addr4);
        let addr6: SocketAddr = "[2606:2800:220:1:248:1893:25c8:1946]:80".parse().unwrap();
        let f3 = Frame::udp_dgram(7, addr6, b"hello-udp");

        let mut buf = Vec::new();
        f1.write_async(&mut buf).await.unwrap();
        f2.write_async(&mut buf).await.unwrap();
        f3.write_async(&mut buf).await.unwrap();

        let mut cursor = &buf[..];
        let r1 = Frame::read_async(&mut cursor).await.unwrap();
        let r2 = Frame::read_async(&mut cursor).await.unwrap();
        let r3 = Frame::read_async(&mut cursor).await.unwrap();
        assert_eq!(r1, f1);
        assert_eq!(r2, f2);
        assert_eq!(r3, f3);

        let decoded_hello: Hello = serde_json::from_slice(&r1.payload).unwrap();
        assert_eq!(decoded_hello, hello);
        assert_eq!(decode_socket_addr(&r2.payload), Some((addr4, 7)));
        let (decoded_addr6, off) = decode_socket_addr(&r3.payload).unwrap();
        assert_eq!(decoded_addr6, addr6);
        assert_eq!(&r3.payload[off..], b"hello-udp");
    }

    #[test]
    fn blocks_loopback_unspecified_and_link_local_targets() {
        assert!(is_blocked_target("127.0.0.1".parse().unwrap()));
        assert!(is_blocked_target("127.10.20.30".parse().unwrap()));
        assert!(is_blocked_target("0.0.0.0".parse().unwrap()));
        assert!(is_blocked_target("169.254.1.2".parse().unwrap()));
        assert!(is_blocked_target("::1".parse().unwrap()));
        assert!(is_blocked_target("::".parse().unwrap()));
        assert!(is_blocked_target("fe80::2".parse().unwrap()));
        assert!(is_blocked_target("::ffff:127.0.0.1".parse().unwrap()));
        assert!(!is_blocked_target("1.1.1.1".parse().unwrap()));
        assert!(!is_blocked_target("192.168.1.10".parse().unwrap()));
        assert!(!is_blocked_target("2606:4700:4700::1111".parse().unwrap()));
    }

    #[test]
    fn dnssd_formats_clean_txt_record() {
        let txt = dnssd_service("R36MAX2 (1024x768)", true, "0123456789ABCDEF9999");
        assert!(txt.contains("Type=_gizlet-usb._tcp\n"));
        assert!(txt.contains("Port=4438\n"));
        assert!(txt.contains("TxtText=v=1 m=R36MAX2(1024x768) s=1 k=0123456789abcdef\n"));
    }
}
