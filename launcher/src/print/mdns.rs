//! Finds IPP printers on the local network with multicast DNS (RFC 6762,
//! 6763). The query comes from an ordinary port, so printers answer it
//! directly and nothing else on the device needs to browse.

use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashMap};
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

/// Asks the local network for the given mDNS service types (e.g.
/// `["_airplay._tcp.local"]`) across every physical non-tunnel IPv4 interface
/// and returns all instances that answer within `wait`.
pub fn browse_services(service_types: &[&str], wait: Duration) -> Result<Vec<ServiceInstance>, String> {
    let wanted: BTreeSet<String> = service_types.iter().map(|s| s.to_lowercase()).collect();
    let destination = SocketAddrV4::new(GROUP, PORT);
    let interfaces = physical_interfaces();

    // Open one socket bound to each physical interface IP so both the outbound
    // multicast source IP and unicast replies stay on the LAN interface even
    // when a VPN / Tailscale tunnel holds the default route.
    let mut sockets: Vec<UdpSocket> = Vec::new();
    for ip in &interfaces {
        if let Ok(sock) = UdpSocket::bind((*ip, 0)) {
            let _ = sock.set_multicast_ttl_v4(255);
            let _ = multicast_from(&sock, ip);
            let _ = sock.set_nonblocking(true);
            sockets.push(sock);
        }
    }
    if sockets.is_empty() {
        let sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).map_err(|e| format!("cannot search the network: {e}"))?;
        let _ = sock.set_multicast_ttl_v4(255);
        let _ = sock.set_nonblocking(true);
        sockets.push(sock);
    }

    let ask = |questions: &[(String, u16)]| -> Result<(), String> {
        let packet = query(questions);
        let mut last = None;
        let mut sent = false;
        for sock in &sockets {
            match sock.send_to(&packet, destination) {
                Ok(_) => sent = true,
                Err(e) => last = Some(e),
            }
        }
        if !sent {
            if let Some(e) = last {
                return Err(format!("cannot search the network: {e}"));
            }
        }
        Ok(())
    };

    let services: Vec<(String, u16)> = service_types.iter().map(|s| ((*s).to_string(), TYPE_PTR)).collect();
    let mut records = Records::for_services(wanted);
    let start = Instant::now();
    let mut buf = [0u8; 9000];
    let mut asked = 0;
    let mut followed = false;
    loop {
        let elapsed = start.elapsed();
        if elapsed >= wait {
            break;
        }
        let next_ask = Duration::from_millis(400 * asked as u64 + 400 * (asked as u64 * asked as u64) / 2);
        if asked < 3 && elapsed >= next_ask {
            ask(&services)?;
            asked += 1;
        } else if asked >= 3 && !followed && elapsed >= wait / 2 {
            followed = true;
            let missing = records.missing();
            if !missing.is_empty() {
                for chunk in missing.chunks(8) {
                    ask(chunk)?;
                }
            }
        }
        let mut got_any = false;
        for sock in &sockets {
            while let Ok((n, _)) = sock.recv_from(&mut buf) {
                records.read(&buf[..n]);
                got_any = true;
            }
        }
        if !got_any {
            let left = wait.saturating_sub(start.elapsed()).min(Duration::from_millis(25));
            if !left.is_zero() {
                std::thread::sleep(left);
            }
        }
    }
    Ok(records.instances_found())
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

fn query(questions: &[(String, u16)]) -> Vec<u8> {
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
        // Class IN, with the unicast-response bit.
        out.extend_from_slice(&0x8001u16.to_be_bytes());
    }
    out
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

    /// The questions to ask for instances and hosts still without records.
    fn missing(&self) -> Vec<(String, u16)> {
        let mut questions = Vec::new();
        for instance in self.instances.values().flatten() {
            let name = self.names.get(instance).cloned().unwrap_or_else(|| instance.clone());
            if !self.srv.contains_key(instance) {
                questions.push((name.clone(), TYPE_SRV));
            }
            if !self.txt.contains_key(instance) {
                questions.push((name, TYPE_TXT));
            }
        }
        for (host, _) in self.srv.values() {
            if !self.a.contains_key(&host.to_lowercase()) {
                questions.push((host.clone(), TYPE_A));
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
    let flags = u16_at(2)?;
    if flags & 0x8000 == 0 {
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
        let length = u16_at(next + 8)? as usize;
        let start = next + 10;
        let rdata = packet.get(start..start + length)?;
        at = start + length;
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
}
