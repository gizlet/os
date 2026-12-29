//! Discovers IPP printers and AirPlay receivers on the local network with
//! multicast DNS (RFC 6762, 6763). For each physical LAN interface we send
//! standard mDNS queries from UDP port 5353 (matching macOS `dns-sd` / iOS
//! AirPlay so responders reply via standard multicast and strict `5353 -> 5353`
//! router/AP filters forward them) alongside per-interface ephemeral sockets
//! (for RFC 6762 §6.7 legacy unicast replies), while a shared `224.0.0.251:5353`
//! listener receives multicast replies and unsolicited announcements.

use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::io;
use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::time::{Duration, Instant};

const GROUP: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
const PORT: u16 = 5353;
const IPP: &str = "_ipp._tcp.local";
const IPPS: &str = "_ipps._tcp.local";
const TYPE_A: u16 = 1;
const TYPE_PTR: u16 = 12;
const TYPE_TXT: u16 = 16;
const TYPE_SRV: u16 = 33;
const CLASS_IN: u16 = 0x0001;
const CLASS_IN_QU: u16 = 0x8001;
const POLL_INTERVAL: Duration = Duration::from_millis(25);
const SENDS_PER_TICK: usize = 16;
const REPLIES_PER_TICK: usize = 64;

/// A printer that answered, with what it advertised.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Found {
    /// The service's instance name, which is the printer's name for people.
    pub name: String,
    /// Its multicast DNS host name, such as `NPIC574FF.local`.
    pub host: String,
    pub address: Option<Ipv4Addr>,
    pub ipp_port: Option<u16>,
    pub ipps_port: Option<u16>,
    /// The IPP resource, such as `ipp/print`.
    pub resource: String,
    pub make_model: String,
    pub uuid: String,
    pub formats: Vec<String>,
    pub airprint: bool,
    pub everywhere: bool,
    pub color: bool,
    pub duplex: bool,
}

impl Found {
    /// Its addresses to try in turn: encrypted first, then by name before by number.
    pub fn uris(&self) -> Vec<String> {
        let mut uris = Vec::new();
        let mut hosts = vec![self.host.clone()];
        if let Some(address) = self.address {
            hosts.push(address.to_string());
        }
        for host in hosts.iter().filter(|h| !h.is_empty()) {
            for (scheme, port) in [("ipps", self.ipps_port), ("ipp", self.ipp_port)] {
                if let Some(port) = port {
                    uris.push(format!("{scheme}://{host}:{port}/{}", self.resource));
                }
            }
        }
        uris
    }

    /// Whether the printer at `uri` is this one: the same host and resource.
    pub fn matches(&self, uri: &str) -> bool {
        let Some((_, rest)) = uri.split_once("://") else { return false };
        let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
        let host = authority.rsplit_once(':').map_or(authority, |(host, _)| host).trim_end_matches('.');
        let same_host = host.eq_ignore_ascii_case(self.host.trim_end_matches('.')) || self.address.is_some_and(|a| host == a.to_string());
        same_host && path.trim_matches('/') == self.resource.trim_matches('/')
    }
}

/// A generic service instance discovered over mDNS.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServiceInstance {
    /// Service type (lowercase), e.g. `_airplay._tcp.local`.
    pub service: String,
    /// Instance label (display name), e.g. `MiProjA1-45791`.
    pub name: String,
    /// Target host name without trailing dot, e.g. `MiProjA1.local`.
    pub host: String,
    pub address: Option<Ipv4Addr>,
    pub port: u16,
    /// Lowercased TXT key -> raw value.
    pub txt: BTreeMap<String, String>,
}

#[cfg(unix)]
fn is_tunnel_interface(name: &str) -> bool {
    name.starts_with("tun")
        || name.starts_with("tap")
        || name.starts_with("tailscale")
        || name.starts_with("utun")
        || name.starts_with("wg")
}

/// Returns whether an IPv4 interface address is eligible for LAN multicast
/// discovery. Preserves link-local (`169.254.0.0/16`) AutoIP links such as
/// directly connected Ethernet printers without DHCP.
fn is_eligible_multicast_ip(ip: Ipv4Addr) -> bool {
    !ip.is_loopback() && !ip.is_unspecified()
}

/// The IPv4 addresses of physical interfaces that are up and can multicast,
/// excluding loopback and VPN/tunnel interfaces (`tun*`, `tap*`, `tailscale*`,
/// `utun*`, `wg*`) so LAN mDNS queries never route into a VPN tunnel.
#[cfg(unix)]
pub(crate) fn physical_interfaces() -> Vec<Ipv4Addr> {
    let mut found = Vec::new();
    let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs fills a list that freeifaddrs releases; entries are read only in between.
    unsafe {
        if libc::getifaddrs(&mut list) != 0 {
            return found;
        }
        let mut entry = list;
        while !entry.is_null() {
            let e = &*entry;
            let flags = e.ifa_flags as libc::c_int;
            let wanted = libc::IFF_UP | libc::IFF_RUNNING | libc::IFF_MULTICAST;
            let skip_flags = libc::IFF_LOOPBACK | libc::IFF_POINTOPOINT;
            let is_tunnel = if !e.ifa_name.is_null() {
                let name = std::ffi::CStr::from_ptr(e.ifa_name).to_string_lossy();
                is_tunnel_interface(&name)
            } else {
                false
            };
            if flags & wanted == wanted
                && flags & skip_flags == 0
                && !is_tunnel
                && !e.ifa_addr.is_null()
                && (*e.ifa_addr).sa_family as libc::c_int == libc::AF_INET
            {
                let address = &*(e.ifa_addr as *const libc::sockaddr_in);
                let ip = Ipv4Addr::from(u32::from_be(address.sin_addr.s_addr));
                if is_eligible_multicast_ip(ip) && !found.contains(&ip) {
                    found.push(ip);
                }
            }
            entry = e.ifa_next;
        }
        libc::freeifaddrs(list);
    }
    found
}

#[cfg(not(unix))]
pub(crate) fn physical_interfaces() -> Vec<Ipv4Addr> {
    Vec::new()
}

/// Sends the socket's multicast out of the interface with `address`.
#[cfg(unix)]
fn multicast_from(socket: &UdpSocket, address: &Ipv4Addr) -> std::io::Result<()> {
    use std::os::unix::io::AsRawFd;
    let value = libc::in_addr { s_addr: u32::from(*address).to_be() };
    // SAFETY: setsockopt reads an in_addr of the size given.
    let result = unsafe {
        libc::setsockopt(
            socket.as_raw_fd(),
            libc::IPPROTO_IP,
            libc::IP_MULTICAST_IF,
            &value as *const libc::in_addr as *const libc::c_void,
            std::mem::size_of::<libc::in_addr>() as libc::socklen_t,
        )
    };
    if result == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
}

#[cfg(not(unix))]
fn multicast_from(_socket: &UdpSocket, _address: &Ipv4Addr) -> std::io::Result<()> {
    Ok(())
}

/// Creates a close-on-exec IPv4 UDP socket with `SO_REUSEADDR` (and
/// `SO_REUSEPORT` on BSD/macOS) so it can share UDP port 5353 with
/// `systemd-resolved` or `mDNSResponder`.
///
/// On Linux we intentionally omit `SO_REUSEPORT`, which enforces same-UID
/// matching and would conflict with `systemd-resolved`.
#[cfg(unix)]
fn shared_udp_socket() -> Option<UdpSocket> {
    use std::os::unix::io::{AsRawFd, FromRawFd};

    #[cfg(target_os = "linux")]
    let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, libc::IPPROTO_UDP) };
    #[cfg(not(target_os = "linux"))]
    let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM, libc::IPPROTO_UDP) };
    if fd < 0 {
        return None;
    }
    // SAFETY: `fd` is a newly created, unowned UDP socket descriptor.
    // Wrapping it immediately ensures every early return closes it cleanly.
    let socket = unsafe { UdpSocket::from_raw_fd(fd) };

    #[cfg(not(target_os = "linux"))]
    unsafe {
        let flags = libc::fcntl(socket.as_raw_fd(), libc::F_GETFD);
        if flags >= 0 {
            let _ = libc::fcntl(socket.as_raw_fd(), libc::F_SETFD, flags | libc::FD_CLOEXEC);
        }
    }

    let yes: libc::c_int = 1;
    // SAFETY: setsockopt reads a c_int of the given size.
    let reuse_ok = unsafe {
        libc::setsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_REUSEADDR,
            &yes as *const libc::c_int as *const libc::c_void,
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        ) == 0
    };
    if !reuse_ok {
        return None;
    }

    #[cfg(any(
        target_os = "macos",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "ios"
    ))]
    unsafe {
        let _ = libc::setsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_REUSEPORT,
            &yes as *const libc::c_int as *const libc::c_void,
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        );
    }

    Some(socket)
}

#[cfg(unix)]
fn bind_ipv4_port(socket: &UdpSocket, addr: Ipv4Addr, port: u16) -> bool {
    use std::os::unix::io::AsRawFd;
    // SAFETY: sockaddr_in is plain old data; zeroing initializes padding.
    let mut sa: libc::sockaddr_in = unsafe { std::mem::zeroed() };
    #[cfg(any(
        target_os = "macos",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "ios"
    ))]
    {
        sa.sin_len = std::mem::size_of::<libc::sockaddr_in>() as u8;
    }
    sa.sin_family = libc::AF_INET as libc::sa_family_t;
    sa.sin_port = port.to_be();
    sa.sin_addr = libc::in_addr { s_addr: u32::from(addr).to_be() };
    // SAFETY: sa is a valid sockaddr_in of size_of::<sockaddr_in>().
    unsafe {
        libc::bind(
            socket.as_raw_fd(),
            &sa as *const libc::sockaddr_in as *const libc::sockaddr,
            std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
        ) == 0
    }
}

/// Opens a shared, non-blocking UDP socket bound to port 5353 and joined to
/// `224.0.0.251` on each physical LAN interface so multicast replies and
/// unsolicited mDNS announcements are received alongside `systemd-resolved` or
/// `mDNSResponder`.
///
/// On Linux we bind `224.0.0.251:5353` with `IP_MULTICAST_ALL = 0` so we
/// receive multicast copies only on our joined physical LAN interfaces without
/// stealing unicast `:5353` traffic from `systemd-resolved`. On BSD/macOS we
/// bind `0.0.0.0:5353`.
#[cfg(unix)]
fn multicast_listener(interfaces: &[Ipv4Addr]) -> Option<UdpSocket> {
    let socket = shared_udp_socket()?;

    #[cfg(target_os = "linux")]
    {
        use std::os::unix::io::AsRawFd;
        let zero: libc::c_int = 0;
        // Receive only multicast groups explicitly joined on physical LAN
        // interfaces, not groups joined elsewhere (e.g. VPN/tunnel sockets).
        let _ = unsafe {
            libc::setsockopt(
                socket.as_raw_fd(),
                libc::IPPROTO_IP,
                libc::IP_MULTICAST_ALL,
                &zero as *const libc::c_int as *const libc::c_void,
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            )
        };
    }

    #[cfg(target_os = "linux")]
    let bound = bind_ipv4_port(&socket, GROUP, PORT) || bind_ipv4_port(&socket, Ipv4Addr::UNSPECIFIED, PORT);
    #[cfg(not(target_os = "linux"))]
    let bound = bind_ipv4_port(&socket, Ipv4Addr::UNSPECIFIED, PORT);
    if !bound {
        return None;
    }

    if interfaces.is_empty() {
        socket.join_multicast_v4(&GROUP, &Ipv4Addr::UNSPECIFIED).ok()?;
    } else {
        let mut joined = false;
        for ip in interfaces {
            if socket.join_multicast_v4(&GROUP, ip).is_ok() {
                joined = true;
            }
        }
        if !joined {
            return None;
        }
    }

    socket.set_nonblocking(true).ok()?;
    Some(socket)
}

#[cfg(not(unix))]
fn multicast_listener(_interfaces: &[Ipv4Addr]) -> Option<UdpSocket> {
    None
}

/// Opens a non-blocking UDP socket bound to `(ip, 5353)` so outbound mDNS
/// queries carry source port 5353 (matching macOS `dns-sd` / iOS AirPlay,
/// RFC 6762 §5.1) instead of triggering legacy unicast handling or being
/// dropped by strict `5353 -> 5353` AP/router multicast filters.
///
/// Any unicast reply addressed to `(ip, 5353)` (e.g. from a `QU` query) is
/// also received directly on this socket.
#[cfg(unix)]
fn standard_mdns_socket(ip: Ipv4Addr) -> Option<UdpSocket> {
    let socket = shared_udp_socket()?;
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::io::AsRawFd;
        let zero: libc::c_int = 0;
        let _ = unsafe {
            libc::setsockopt(
                socket.as_raw_fd(),
                libc::IPPROTO_IP,
                libc::IP_MULTICAST_ALL,
                &zero as *const libc::c_int as *const libc::c_void,
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            )
        };
    }
    if !bind_ipv4_port(&socket, ip, PORT) {
        return None;
    }
    socket.set_nonblocking(true).ok()?;
    let _ = socket.set_multicast_ttl_v4(255);
    if !ip.is_unspecified() {
        let _ = multicast_from(&socket, &ip);
    }
    Some(socket)
}

#[cfg(not(unix))]
fn standard_mdns_socket(_ip: Ipv4Addr) -> Option<UdpSocket> {
    None
}

struct BoundSocket {
    socket: UdpSocket,
    pending: PendingQueries,
    /// True for sockets bound to UDP port 5353 (standard RFC 6762 mDNS);
    /// false for ephemeral-port sockets (RFC 6762 §6.7 legacy unicast).
    standard_port: bool,
}

impl BoundSocket {
    fn new(socket: UdpSocket, standard_port: bool) -> Self {
        BoundSocket {
            socket,
            pending: PendingQueries::default(),
            standard_port,
        }
    }
}

#[derive(Default)]
struct PendingQueries {
    packets: VecDeque<Vec<u8>>,
}

#[derive(Default)]
struct SendStatus {
    sent_any: bool,
    had_transient: bool,
    last_error: Option<io::Error>,
}

impl SendStatus {
    /// A temporarily blocked datagram stays at the front of its queue.
    fn record(&mut self, result: io::Result<usize>) -> bool {
        match result {
            Ok(_) => self.sent_any = true,
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => {
                self.had_transient = true;
                self.last_error.get_or_insert(e);
                return false;
            }
            Err(e) => self.last_error = Some(e),
        }
        true
    }
}

impl PendingQueries {
    fn queue(&mut self, packet: &[u8]) {
        // A scheduled repeat may already be waiting for space on this socket.
        if !self.packets.iter().any(|queued| queued == packet) {
            self.packets.push_back(packet.to_vec());
        }
    }

    fn is_empty(&self) -> bool {
        self.packets.is_empty()
    }

    fn send_batch(&mut self, status: &mut SendStatus, mut send: impl FnMut(&[u8]) -> io::Result<usize>) {
        for _ in 0..SENDS_PER_TICK {
            let Some(packet) = self.packets.front() else { break };
            if !status.record(send(packet)) {
                break;
            }
            self.packets.pop_front();
        }
    }
}

/// Asks the local network for the given mDNS service types (e.g.
/// `["_airplay._tcp.local"]`) across every physical non-tunnel IPv4 interface
/// and returns all instances that answer within `wait`.
pub fn browse_services(service_types: &[&str], wait: Duration) -> Result<Vec<ServiceInstance>, String> {
    if service_types.is_empty() {
        return Ok(Vec::new());
    }
    let destination = SocketAddrV4::new(GROUP, PORT);
    let interfaces = physical_interfaces();

    // For each physical interface, open:
    // 1. A best-effort standard mDNS socket bound to `(ip, 5353)` so queries
    //    originate from port 5353 (matching macOS `dns-sd` / iOS AirPlay) and
    //    trigger standard multicast responses on `224.0.0.251:5353`.
    // 2. An ephemeral socket bound to `(ip, 0)` so RFC 6762 §6.7 legacy
    //    unicast replies also return directly on the LAN interface even behind
    //    a VPN / Tailscale tunnel or if port 5353 cannot be bound.
    let mut bound: Vec<BoundSocket> = Vec::new();
    for ip in &interfaces {
        if let Some(sock) = standard_mdns_socket(*ip) {
            bound.push(BoundSocket::new(sock, true));
        }
        if let Ok(sock) = UdpSocket::bind((*ip, 0)) {
            if sock.set_nonblocking(true).is_err() {
                continue;
            }
            let _ = sock.set_multicast_ttl_v4(255);
            let _ = multicast_from(&sock, ip);
            bound.push(BoundSocket::new(sock, false));
        }
    }
    if bound.is_empty() {
        if let Some(sock) = standard_mdns_socket(Ipv4Addr::UNSPECIFIED) {
            bound.push(BoundSocket::new(sock, true));
        }
        let ephemeral = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).and_then(|sock| {
            sock.set_nonblocking(true)?;
            let _ = sock.set_multicast_ttl_v4(255);
            Ok(sock)
        });
        match ephemeral {
            Ok(sock) => bound.push(BoundSocket::new(sock, false)),
            Err(e) if bound.is_empty() => return Err(format!("cannot search the network: {e}")),
            Err(_) => {}
        }
    }

    // Also listen on shared 224.0.0.251:5353 so standard multicast replies and
    // unsolicited mDNS announcements (e.g. Android NSD / TVs) are received.
    let multicast_rx = multicast_listener(&interfaces);

    browse_on(bound, multicast_rx, service_types, wait, |socket, packet| {
        socket.send_to(packet, destination)
    })
}

fn browse_on(
    mut bound: Vec<BoundSocket>,
    multicast_rx: Option<UdpSocket>,
    service_types: &[&str],
    wait: Duration,
    mut send: impl FnMut(&UdpSocket, &[u8]) -> io::Result<usize>,
) -> Result<Vec<ServiceInstance>, String> {
    if service_types.is_empty() {
        return Ok(Vec::new());
    }
    // Emit one question per datagram so strict RFC 6762 §6.7 legacy responders
    // (which only accept QDCOUNT == 1) answer reliably. Standard port-5353
    // sockets lead with QM (0x0001) to elicit standard multicast responses
    // (matching macOS `dns-sd` / iOS AirPlay) and alternate with QU (0x8001);
    // ephemeral sockets lead with QU (0x8001) and alternate with QM (0x0001).
    let browse_qu: Vec<Vec<u8>> = service_types
        .iter()
        .map(|s| query_with_class(&[((*s).to_string(), TYPE_PTR)], CLASS_IN_QU))
        .collect();
    let browse_qm: Vec<Vec<u8>> = service_types
        .iter()
        .map(|s| query_with_class(&[((*s).to_string(), TYPE_PTR)], CLASS_IN))
        .collect();
    let mut records = Records::for_services(service_types.iter().map(|s| s.to_lowercase()).collect());
    let mut status = SendStatus::default();
    let start = Instant::now();
    let mut buf = [0u8; 9000];
    let mut asked = 0;
    let mut followed = false;

    let drain = |socket: &UdpSocket, records: &mut Records, buf: &mut [u8]| {
        for _ in 0..REPLIES_PER_TICK {
            let Ok((n, _)) = socket.recv_from(buf) else { break };
            records.read(&buf[..n]);
        }
    };

    loop {
        // Drain replies before retrying sends, including replies from the last tick.
        for b in &bound {
            drain(&b.socket, &mut records, &mut buf);
        }
        if let Some(rx) = &multicast_rx {
            drain(rx, &mut records, &mut buf);
        }
        let elapsed = start.elapsed();
        if elapsed >= wait {
            break;
        }
        let next_ask = Duration::from_millis(400 * asked as u64 + 400 * (asked as u64 * asked as u64) / 2);
        if asked < 3 && elapsed >= next_ask {
            for b in &mut bound {
                let use_qm = if b.standard_port { asked != 1 } else { asked == 1 };
                let wave = if use_qm { &browse_qm } else { &browse_qu };
                for packet in wave {
                    b.pending.queue(packet);
                }
            }
            asked += 1;
        } else if asked >= 3 && !followed && elapsed >= wait / 2 {
            followed = true;
            let missing = records.missing();
            let qu_followups: Vec<Vec<u8>> = missing
                .iter()
                .map(|q| query_with_class(std::slice::from_ref(q), CLASS_IN_QU))
                .collect();
            let qm_followups: Vec<Vec<u8>> = missing
                .iter()
                .map(|q| query_with_class(std::slice::from_ref(q), CLASS_IN))
                .collect();
            for b in &mut bound {
                let (first, second) = if b.standard_port {
                    (&qm_followups, &qu_followups)
                } else {
                    (&qu_followups, &qm_followups)
                };
                for packet in first.iter().chain(second.iter()) {
                    b.pending.queue(packet);
                }
            }
        }
        for b in &mut bound {
            let socket = &b.socket;
            b.pending.send_batch(&mut status, |packet| send(socket, packet));
        }
        if !status.sent_any
            && !status.had_transient
            && status.last_error.is_some()
            && records.instances.is_empty()
            && bound.iter().all(|b| b.pending.is_empty())
        {
            if let Some(e) = status.last_error {
                return Err(format!("cannot search the network: {e}"));
            }
        }
        let left = wait.saturating_sub(start.elapsed()).min(POLL_INTERVAL);
        if !left.is_zero() {
            std::thread::sleep(left);
        }
    }
    let found = records.instances_found();
    if found.is_empty() && !status.sent_any {
        if let Some(e) = status.last_error {
            return Err(format!("cannot search the network: {e}"));
        }
    }
    Ok(found)
}

/// Asks the network for IPP printers and returns those that answer within `wait`.
pub fn browse(wait: Duration) -> Result<Vec<Found>, String> {
    let raw = browse_services(&[IPP, IPPS], wait)?;
    Ok(printers_from_instances(raw))
}

fn printers_from_instances(instances: Vec<ServiceInstance>) -> Vec<Found> {
    let mut printers: Vec<Found> = Vec::new();
    for inst in instances {
        let secure = inst.service == IPPS;
        let uuid = inst.txt.get("uuid").cloned().unwrap_or_default().to_lowercase();
        let resource = inst.txt.get("rp").cloned().unwrap_or_else(|| "ipp/print".into());
        let same = |p: &Found| {
            if !uuid.is_empty() && !p.uuid.is_empty() {
                p.uuid == uuid
            } else {
                p.host.eq_ignore_ascii_case(&inst.host) && p.resource == resource
            }
        };
        let index = match printers.iter().position(same) {
            Some(index) => index,
            None => {
                let formats: Vec<String> = inst
                    .txt
                    .get("pdl")
                    .map(|p| p.split(',').map(|f| f.trim().to_lowercase()).filter(|f| !f.is_empty()).collect())
                    .unwrap_or_default();
                let flag = |key: &str| inst.txt.get(key).is_some_and(|v| v.eq_ignore_ascii_case("t"));
                let urf = inst.txt.get("urf").is_some_and(|v| !v.is_empty() && !v.eq_ignore_ascii_case("none"));
                printers.push(Found {
                    name: inst.name,
                    host: inst.host,
                    address: inst.address,
                    resource,
                    make_model: inst.txt.get("ty").cloned().unwrap_or_default(),
                    uuid,
                    airprint: urf || formats.iter().any(|f| f == "image/urf"),
                    everywhere: formats.iter().any(|f| f == "image/pwg-raster"),
                    formats,
                    color: flag("color"),
                    duplex: flag("duplex"),
                    ..Found::default()
                });
                printers.len() - 1
            }
        };
        let printer = &mut printers[index];
        if printer.address.is_none() {
            printer.address = inst.address;
        }
        if secure {
            printer.ipps_port = Some(inst.port);
        } else {
            printer.ipp_port = Some(inst.port);
        }
    }
    printers.sort_by_key(|p| p.name.to_lowercase());
    printers
}

fn query_with_class(questions: &[(String, u16)], qclass: u16) -> Vec<u8> {
    let mut out = vec![0, 0, 0, 0];
    out.extend_from_slice(&(questions.len() as u16).to_be_bytes());
    out.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
    for (name, kind) in questions {
        for label in split_name(name) {
            out.push(label.len().min(63) as u8);
            out.extend_from_slice(&label.as_bytes()[..label.len().min(63)]);
        }
        out.push(0);
        out.extend_from_slice(&kind.to_be_bytes());
        out.extend_from_slice(&qclass.to_be_bytes());
    }
    out
}

#[cfg(test)]
fn query(questions: &[(String, u16)]) -> Vec<u8> {
    query_with_class(questions, CLASS_IN_QU)
}

/// The labels of a name. An instance name may hold dots in its first label,
/// written `\.` here.
fn split_name(name: &str) -> Vec<String> {
    let mut labels = vec![String::new()];
    let mut chars = name.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => labels.last_mut().unwrap().extend(chars.next()),
            '.' => labels.push(String::new()),
            c => labels.last_mut().unwrap().push(c),
        }
    }
    labels.retain(|l| !l.is_empty());
    labels
}

fn join_name(labels: &[String]) -> String {
    labels.iter().map(|l| l.replace('\\', "\\\\").replace('.', "\\.")).collect::<Vec<_>>().join(".")
}

struct Records {
    /// Service types accepted for PTR records (lowercase).
    wanted_services: BTreeSet<String>,
    /// Instance names under each service type.
    instances: BTreeMap<String, BTreeSet<String>>,
    /// Instance → (host, port).
    srv: HashMap<String, (String, u16)>,
    txt: HashMap<String, BTreeMap<String, String>>,
    a: HashMap<String, Ipv4Addr>,
    /// Lowercase name → the name as the device wrote it.
    names: HashMap<String, String>,
}

impl Default for Records {
    fn default() -> Self {
        Self::for_services([IPP.to_string(), IPPS.to_string()].into_iter().collect())
    }
}

impl Records {
    fn for_services(wanted_services: BTreeSet<String>) -> Self {
        Records {
            wanted_services,
            instances: BTreeMap::new(),
            srv: HashMap::new(),
            txt: HashMap::new(),
            a: HashMap::new(),
            names: HashMap::new(),
        }
    }

    fn key(&mut self, name: &str) -> String {
        let key = name.to_lowercase();
        self.names.entry(key.clone()).or_insert_with(|| name.to_string());
        key
    }

    fn read(&mut self, packet: &[u8]) {
        let Some(records) = parse(packet) else { return };
        for record in records {
            let owner = self.key(&record.name);
            match record.data {
                Data::Ptr(target) if self.wanted_services.contains(&owner) => {
                    let target = self.key(&target);
                    self.instances.entry(owner).or_default().insert(target);
                }
                Data::Srv(host, port) => {
                    self.srv.insert(owner, (host.trim_end_matches('.').to_string(), port));
                }
                Data::Txt(entries) => {
                    self.txt.insert(owner, entries);
                }
                Data::A(address) => {
                    self.a.insert(owner, address);
                }
                Data::Ptr(_) => {}
            }
        }
    }

    /// The questions to ask for wanted instances and their hosts still without records.
    fn missing(&self) -> Vec<(String, u16)> {
        let mut questions = Vec::new();
        for instance in self.instances.values().flatten() {
            let name = self.names.get(instance).cloned().unwrap_or_else(|| instance.clone());
            if let Some((host, _)) = self.srv.get(instance) {
                if !self.a.contains_key(&host.to_lowercase()) {
                    questions.push((host.clone(), TYPE_A));
                }
            } else {
                questions.push((name.clone(), TYPE_SRV));
            }
            if !self.txt.contains_key(instance) {
                questions.push((name, TYPE_TXT));
            }
        }
        questions.sort();
        questions.dedup();
        questions
    }

    fn instances_found(&self) -> Vec<ServiceInstance> {
        let mut out = Vec::new();
        for (service, instances) in &self.instances {
            for instance in instances {
                let Some((host, port)) = self.srv.get(instance) else { continue };
                let txt = self.txt.get(instance).cloned().unwrap_or_default();
                let label = self.names.get(instance).map(|n| split_name(n)).and_then(|l| l.into_iter().next()).unwrap_or_default();
                out.push(ServiceInstance {
                    service: service.clone(),
                    name: label,
                    host: host.clone(),
                    address: self.a.get(&host.to_lowercase()).copied(),
                    port: *port,
                    txt,
                });
            }
        }
        out
    }

    #[cfg(test)]
    fn found(&self) -> Vec<Found> {
        printers_from_instances(self.instances_found())
    }
}

struct Record {
    name: String,
    data: Data,
}

enum Data {
    Ptr(String),
    Srv(String, u16),
    Txt(BTreeMap<String, String>),
    A(Ipv4Addr),
}

/// The answer, authority and additional records of a response.
fn parse(packet: &[u8]) -> Option<Vec<Record>> {
    let u16_at = |at: usize| packet.get(at..at + 2).map(|b| u16::from_be_bytes([b[0], b[1]]));
    let u32_at = |at: usize| packet.get(at..at + 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
    let flags = u16_at(2)?;
    // Must be a response (QR = 1) with no error (RCODE = 0, RFC 6762 §18.3).
    if flags & 0x8000 == 0 || flags & 0x000F != 0 {
        return None;
    }
    let questions = u16_at(4)?;
    let records = u16_at(6)? as usize + u16_at(8)? as usize + u16_at(10)? as usize;
    let mut at = 12;
    for _ in 0..questions {
        at = read_name(packet, at)?.1 + 4;
    }
    let mut out = Vec::new();
    for _ in 0..records {
        let (labels, next) = read_name(packet, at)?;
        let kind = u16_at(next)?;
        let ttl = u32_at(next + 4)?;
        let length = u16_at(next + 8)? as usize;
        let start = next + 10;
        let rdata = packet.get(start..start + length)?;
        at = start + length;
        // RFC 6762 §10.1: TTL 0 is a goodbye packet withdrawing the record.
        if ttl == 0 {
            continue;
        }
        let data = match kind {
            TYPE_PTR => Data::Ptr(join_name(&read_name(packet, start)?.0)),
            TYPE_SRV if length >= 7 => {
                let port = u16::from_be_bytes([rdata[4], rdata[5]]);
                Data::Srv(read_name(packet, start + 6)?.0.join("."), port)
            }
            TYPE_TXT => {
                let mut entries = BTreeMap::new();
                let mut i = 0;
                while i < rdata.len() {
                    let n = rdata[i] as usize;
                    let Some(entry) = rdata.get(i + 1..i + 1 + n) else { break };
                    let entry = String::from_utf8_lossy(entry);
                    let (key, value) = entry.split_once('=').unwrap_or((&entry, ""));
                    // The first occurrence of a key counts (RFC 6763, 6.4).
                    entries.entry(key.to_lowercase()).or_insert_with(|| value.to_string());
                    i += 1 + n;
                }
                Data::Txt(entries)
            }
            TYPE_A if length == 4 => Data::A(Ipv4Addr::new(rdata[0], rdata[1], rdata[2], rdata[3])),
            _ => continue,
        };
        out.push(Record { name: join_name(&labels), data });
    }
    Some(out)
}

/// The labels of the name at `at`, following compression pointers, and where the name ends.
fn read_name(packet: &[u8], mut at: usize) -> Option<(Vec<String>, usize)> {
    let mut labels = Vec::new();
    let mut end = None;
    for _ in 0..128 {
        let length = *packet.get(at)? as usize;
        if length == 0 {
            return Some((labels, end.unwrap_or(at + 1)));
        }
        if length & 0xC0 == 0xC0 {
            let pointer = ((length & 0x3F) << 8) | *packet.get(at + 1)? as usize;
            end.get_or_insert(at + 2);
            at = pointer;
            continue;
        }
        labels.push(String::from_utf8_lossy(packet.get(at + 1..at + 1 + length)?).into_owned());
        at += 1 + length;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(out: &mut Vec<u8>, labels: &[&str]) {
        for label in labels {
            out.push(label.len() as u8);
            out.extend_from_slice(label.as_bytes());
        }
        out.push(0);
    }

    fn record(out: &mut Vec<u8>, owner: &[u8], kind: u16, rdata: &[u8]) {
        out.extend_from_slice(owner);
        out.extend_from_slice(&kind.to_be_bytes());
        out.extend_from_slice(&0x8001u16.to_be_bytes());
        out.extend_from_slice(&120u32.to_be_bytes());
        out.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
        out.extend_from_slice(rdata);
    }

    /// An answer like the HP M277dw's: PTR, then SRV, TXT and A in the additional section.
    fn answer(service: &str, port: u16) -> Vec<u8> {
        let mut packet = vec![0, 0, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 3];
        let mut owner = Vec::new();
        name(&mut owner, &[service, "_tcp", "local"]);
        let mut instance = Vec::new();
        name(&mut instance, &["HP Color LaserJet MFP M277dw", service, "_tcp", "local"]);
        record(&mut packet, &owner, TYPE_PTR, &instance);
        let mut srv = vec![0, 0, 0, 0];
        srv.extend_from_slice(&port.to_be_bytes());
        let mut host = Vec::new();
        name(&mut host, &["NPIC574FF", "local"]);
        srv.extend_from_slice(&host);
        // The instance name again, compressed to point at the PTR record's rdata.
        let instance_at = 12 + owner.len() + 10;
        let pointer = [0xC0 | (instance_at >> 8) as u8, instance_at as u8];
        record(&mut packet, &pointer, TYPE_SRV, &srv);
        let mut txt = Vec::new();
        for entry in ["txtvers=1", "rp=ipp/print", "ty=HP Color LaserJet MFP M277dw", "pdl=image/urf,application/pdf,image/jpeg",
                      "URF=V1.4,CP99,W8,SRGB24,DM1,RS600", "Color=T", "Duplex=T", "UUID=564E4238-4842-5243-4E32-B05ADAC574FF"] {
            txt.push(entry.len() as u8);
            txt.extend_from_slice(entry.as_bytes());
        }
        record(&mut packet, &pointer, TYPE_TXT, &txt);
        record(&mut packet, &host, TYPE_A, &[192, 168, 1, 23]);
        packet
    }

    #[test]
    fn an_airprint_printer_answering_both_services_is_found_once() {
        let mut records = Records::default();
        records.read(&answer("_ipp", 631));
        records.read(&answer("_ipps", 631));
        assert!(records.missing().is_empty());
        let found = records.found();
        assert_eq!(found.len(), 1);
        let printer = &found[0];
        assert_eq!(printer.name, "HP Color LaserJet MFP M277dw");
        assert_eq!(printer.host, "NPIC574FF.local");
        assert_eq!(printer.address, Some(Ipv4Addr::new(192, 168, 1, 23)));
        assert_eq!((printer.ipp_port, printer.ipps_port), (Some(631), Some(631)));
        assert!(printer.airprint && !printer.everywhere && printer.color && printer.duplex);
        assert_eq!(printer.uuid, "564e4238-4842-5243-4e32-b05adac574ff");
        assert_eq!(
            printer.uris(),
            [
                "ipps://NPIC574FF.local:631/ipp/print",
                "ipp://NPIC574FF.local:631/ipp/print",
                "ipps://192.168.1.23:631/ipp/print",
                "ipp://192.168.1.23:631/ipp/print"
            ]
        );
        assert!(printer.matches("ipps://npic574ff.local.:631/ipp/print"));
        assert!(printer.matches("ipp://192.168.1.23/ipp/print"));
        assert!(!printer.matches("ipp://NPIC574FF.local/ipp/faxout"));
    }

    #[test]
    fn a_printer_without_its_records_is_asked_again() {
        let mut packet = answer("_ipp", 631);
        // Keep only the PTR answer.
        packet[11] = 0;
        let mut records = Records::default();
        records.read(&packet);
        assert!(records.found().is_empty());
        let missing = records.missing();
        assert_eq!(missing.len(), 2);
        assert!(missing.iter().all(|(name, _)| name == "HP Color LaserJet MFP M277dw._ipp._tcp.local"));
        let query = query(&missing);
        assert_eq!(&query[4..6], &[0, 2]);
    }

    #[test]
    fn names_with_dots_keep_their_labels() {
        let name = join_name(&["Office v2.1".into(), "_ipp".into(), "_tcp".into(), "local".into()]);
        assert_eq!(name, "Office v2\\.1._ipp._tcp.local");
        assert_eq!(split_name(&name), ["Office v2.1", "_ipp", "_tcp", "local"]);
    }

    #[test]
    fn multicast_interface_filter_keeps_link_local_and_skips_loopback_and_tunnels() {
        assert!(is_eligible_multicast_ip(Ipv4Addr::new(169, 254, 12, 34)));
        assert!(is_eligible_multicast_ip(Ipv4Addr::new(192, 168, 1, 50)));
        assert!(!is_eligible_multicast_ip(Ipv4Addr::LOCALHOST));
        assert!(!is_eligible_multicast_ip(Ipv4Addr::UNSPECIFIED));
        #[cfg(unix)]
        {
            assert!(is_tunnel_interface("tun0"));
            assert!(is_tunnel_interface("tun-usb0"));
            assert!(is_tunnel_interface("tailscale0"));
            assert!(is_tunnel_interface("wg0"));
            assert!(is_tunnel_interface("utun4"));
            assert!(!is_tunnel_interface("eth0"));
            assert!(!is_tunnel_interface("wlan0"));
        }
    }

    fn record_with_ttl(out: &mut Vec<u8>, owner: &[u8], kind: u16, ttl: u32, rdata: &[u8]) {
        out.extend_from_slice(owner);
        out.extend_from_slice(&kind.to_be_bytes());
        out.extend_from_slice(&0x8001u16.to_be_bytes());
        out.extend_from_slice(&ttl.to_be_bytes());
        out.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
        out.extend_from_slice(rdata);
    }

    #[test]
    fn receives_multicast_only_replies_when_responder_ignores_ephemeral_port() {
        let ephemeral = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        ephemeral.set_nonblocking(true).unwrap();
        let multicast_rx = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        multicast_rx.set_nonblocking(true).unwrap();
        let multicast_addr = multicast_rx.local_addr().unwrap();
        let responder = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();

        let mut sent = 0usize;
        let found = browse_on(
            vec![BoundSocket::new(ephemeral, false)],
            Some(multicast_rx),
            &["_airplay._tcp.local"],
            Duration::from_millis(200),
            |_, packet| {
                sent += 1;
                if sent == 1 {
                    // Responder ignores the ephemeral source port and replies to multicast only.
                    responder.send_to(&answer("_airplay", 7000), multicast_addr)?;
                }
                Ok(packet.len())
            },
        )
        .unwrap();

        assert_eq!(found.len(), 1);
        assert_eq!(found[0].service, "_airplay._tcp.local");
        assert_eq!(found[0].port, 7000);
        assert_eq!(found[0].address, Some(Ipv4Addr::new(192, 168, 1, 23)));
    }

    #[test]
    fn sends_single_question_qu_then_qm_waves() {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        socket.set_nonblocking(true).unwrap();

        let mut seen = Vec::new();
        let _ = browse_on(
            vec![BoundSocket::new(socket, false)],
            None,
            &["_airplay._tcp.local", "_raop._tcp.local"],
            Duration::from_millis(750),
            |_, packet| {
                seen.push(packet.to_vec());
                Ok(packet.len())
            },
        )
        .unwrap();

        // Wave 0 at 0ms (2 QU packets) + Wave 1 at 600ms (2 QM packets).
        assert!(seen.len() >= 4, "expected at least 2 waves of 2 single-question packets, got {}", seen.len());
        for pkt in &seen {
            assert_eq!(&pkt[4..6], &[0, 1], "every query must carry QDCOUNT == 1");
        }
        let qclass_of = |pkt: &[u8]| u16::from_be_bytes([pkt[pkt.len() - 2], pkt[pkt.len() - 1]]);
        assert_eq!(qclass_of(&seen[0]), CLASS_IN_QU);
        assert_eq!(qclass_of(&seen[1]), CLASS_IN_QU);
        assert_eq!(qclass_of(&seen[2]), CLASS_IN);
        assert_eq!(qclass_of(&seen[3]), CLASS_IN);
    }

    #[test]
    fn standard_port_socket_leads_with_qm_then_qu_and_receives_unicast_replies() {
        let std_sock = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        std_sock.set_nonblocking(true).unwrap();
        let std_addr = std_sock.local_addr().unwrap();
        let eph_sock = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        eph_sock.set_nonblocking(true).unwrap();
        let responder = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();

        let mut std_qclasses = Vec::new();
        let mut eph_qclasses = Vec::new();
        let found = browse_on(
            vec![BoundSocket::new(std_sock, true), BoundSocket::new(eph_sock, false)],
            None,
            &["_airplay._tcp.local"],
            Duration::from_millis(750),
            |sock, packet| {
                assert_eq!(&packet[4..6], &[0, 1], "every query must carry QDCOUNT == 1");
                let qclass = u16::from_be_bytes([packet[packet.len() - 2], packet[packet.len() - 1]]);
                if sock.local_addr()? == std_addr {
                    std_qclasses.push(qclass);
                    if std_qclasses.len() == 2 {
                        // Simulate a unicast reply back to the port-5353 sender socket on QU wave.
                        responder.send_to(&answer("_airplay", 7000), std_addr)?;
                    }
                } else {
                    eph_qclasses.push(qclass);
                }
                Ok(packet.len())
            },
        )
        .unwrap();

        assert!(std_qclasses.len() >= 2, "expected QM + QU waves on standard socket, got {std_qclasses:?}");
        assert_eq!(std_qclasses[0], CLASS_IN);
        assert_eq!(std_qclasses[1], CLASS_IN_QU);
        assert!(eph_qclasses.len() >= 2, "expected QU + QM waves on ephemeral socket, got {eph_qclasses:?}");
        assert_eq!(eph_qclasses[0], CLASS_IN_QU);
        assert_eq!(eph_qclasses[1], CLASS_IN);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].service, "_airplay._tcp.local");
        assert_eq!(found[0].port, 7000);
    }

    #[test]
    fn blocked_send_does_not_hide_replies_and_retries() {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        socket.set_nonblocking(true).unwrap();
        let responder = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();

        let mut attempts = 0usize;
        let found = browse_on(
            vec![BoundSocket::new(socket, false)],
            None,
            &[IPP, IPPS],
            Duration::from_millis(500),
            |sock, packet| {
                attempts += 1;
                match attempts {
                    1 => Err(io::ErrorKind::WouldBlock.into()),
                    2 => {
                        responder.send_to(&answer("_ipp", 631), sock.local_addr()?)?;
                        Ok(packet.len())
                    }
                    3 => Err(io::ErrorKind::Interrupted.into()),
                    _ => {
                        responder.send_to(&answer("_ipps", 443), sock.local_addr()?)?;
                        Ok(packet.len())
                    }
                }
            },
        )
        .unwrap();

        assert_eq!(attempts, 4);
        assert_eq!(
            found.iter().map(|d| (d.service.as_str(), d.port)).collect::<Vec<_>>(),
            [(IPP, 631), (IPPS, 443)]
        );
    }

    #[test]
    fn pending_queries_batches_sends_and_deduplicates_repeats() {
        let mut pending = PendingQueries::default();
        for i in 0..(SENDS_PER_TICK + 4) {
            pending.queue(&[i as u8]);
        }
        // Re-queuing an already pending packet must not duplicate it.
        pending.queue(&[0u8]);

        let mut status = SendStatus::default();
        let mut sent = Vec::new();
        pending.send_batch(&mut status, |pkt| {
            sent.push(pkt[0]);
            Ok(pkt.len())
        });
        assert_eq!(sent.len(), SENDS_PER_TICK);
        assert_eq!(sent[0], 0);
        assert!(!pending.is_empty());

        sent.clear();
        pending.send_batch(&mut status, |pkt| {
            sent.push(pkt[0]);
            Ok(pkt.len())
        });
        assert_eq!(sent.len(), 4);
        assert!(pending.is_empty());
    }

    #[test]
    fn reports_permanent_error_immediately_when_no_query_could_be_sent() {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        socket.set_nonblocking(true).unwrap();
        let start = Instant::now();
        let err = browse_on(
            vec![BoundSocket::new(socket, false)],
            None,
            &[IPP],
            Duration::from_secs(3),
            |_, _| Err(io::Error::new(io::ErrorKind::NetworkUnreachable, "no route")),
        )
        .unwrap_err();
        assert!(err.contains("no route"), "{err}");
        assert!(start.elapsed() < Duration::from_secs(1), "permanent error should fail fast without waiting full timeout");
    }

    #[test]
    fn ignores_ttl_zero_goodbye_and_unrelated_multicast_srv_in_missing() {
        // 1. A TTL=0 goodbye packet must not register an instance.
        let mut goodbye = vec![0, 0, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 0];
        let mut owner = Vec::new();
        name(&mut owner, &["_airplay", "_tcp", "local"]);
        let mut instance = Vec::new();
        name(&mut instance, &["Leaving TV", "_airplay", "_tcp", "local"]);
        record_with_ttl(&mut goodbye, &owner, TYPE_PTR, 0, &instance);

        let mut records = Records::for_services(["_airplay._tcp.local".to_string()].into_iter().collect());
        records.read(&goodbye);
        assert!(records.instances.is_empty());

        // 2. An unrelated SRV arriving on shared multicast 5353 must not trigger
        //    TYPE_A follow-up queries in missing().
        let mut unrelated = vec![0, 0, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 0];
        let mut other_inst = Vec::new();
        name(&mut other_inst, &["LivingRoom", "_googlecast", "_tcp", "local"]);
        let mut srv = vec![0, 0, 0, 0];
        srv.extend_from_slice(&8009u16.to_be_bytes());
        let mut host = Vec::new();
        name(&mut host, &["chromecast-1234", "local"]);
        srv.extend_from_slice(&host);
        record(&mut unrelated, &other_inst, TYPE_SRV, &srv);

        records.read(&unrelated);
        assert!(records.missing().is_empty(), "unrelated multicast SRV should not pollute missing()");
    }
}
