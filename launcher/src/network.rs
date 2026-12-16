//! The device's network connections: which interfaces carry an address, what
//! kind they are, and a fingerprint that changes when the device joins another network.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::net::IpAddr;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Wifi,
    Ethernet,
    /// A cellular modem, or a point-to-point link such as PPP.
    Cellular,
    Other,
}

/// An interface with a carrier and an address other hosts can reach.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Link {
    pub name: String,
    pub kind: Kind,
    pub addresses: Vec<IpAddr>,
    /// Changes each time the link reconnects (Linux's `carrier_changes`), so
    /// another network that hands out the same address is still told apart.
    pub connection: u64,
}

impl Link {
    /// The address to show: routable IPv4 first, then IPv4 link-local (such as
    /// direct-cable `usb0`), then IPv6.
    pub fn address(&self) -> Option<IpAddr> {
        self.addresses
            .iter()
            .find(|address| matches!(address, IpAddr::V4(v4) if !v4.is_link_local()))
            .or_else(|| self.addresses.iter().find(|address| address.is_ipv4()))
            .or(self.addresses.first())
            .copied()
    }
}

/// Identifies the networks the device is on. It stays the same while the
/// device keeps its connections and addresses, so what was learned about the
/// network, such as the public IP, holds until it changes.
pub fn key(links: &[Link]) -> u64 {
    let mut hasher = DefaultHasher::new();
    links.hash(&mut hasher);
    hasher.finish()
}

/// Whether [`links`] can see this system's interfaces.
pub const SUPPORTED: bool = cfg!(unix);

/// The connected interfaces, physical ones first, in a stable order. Loopback,
/// tunnels such as Tailscale's, container and VM bridges and link-local
/// addresses are left out.
#[cfg(unix)]
pub fn links() -> Vec<Link> {
    let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
    if unsafe { libc::getifaddrs(&mut list) } != 0 {
        return Vec::new();
    }
    let mut links: Vec<Link> = Vec::new();
    let mut current = list;
    while !current.is_null() {
        let entry = unsafe { &*current };
        current = entry.ifa_next;
        let flags = entry.ifa_flags;
        // RUNNING as well as UP: an unplugged cable or a lost Wi-Fi link can keep the address.
        let connected = flags & libc::IFF_UP as u32 != 0 && flags & libc::IFF_RUNNING as u32 != 0;
        if !connected || flags & libc::IFF_LOOPBACK as u32 != 0 || entry.ifa_addr.is_null() {
            continue;
        }
        let name = unsafe { std::ffi::CStr::from_ptr(entry.ifa_name) }.to_string_lossy().into_owned();
        let Some(address) = (unsafe { socket_address(entry.ifa_addr) }).filter(|addr| routable_for(&name, addr)) else {
            continue;
        };
        match links.iter_mut().find(|link| link.name == name) {
            Some(link) => link.addresses.push(address),
            None => {
                let Some(kind) = kind(&name, flags & libc::IFF_POINTOPOINT as u32 != 0) else { continue };
                let connection = connection(&name);
                links.push(Link { name, kind, addresses: vec![address], connection });
            }
        }
    }
    unsafe { libc::freeifaddrs(list) };
    for link in &mut links {
        link.addresses.sort();
    }
    links.sort_by(|a, b| (a.kind == Kind::Other, &a.name).cmp(&(b.kind == Kind::Other, &b.name)));
    links
}

#[cfg(not(unix))]
pub fn links() -> Vec<Link> {
    Vec::new()
}

#[cfg(unix)]
unsafe fn socket_address(address: *const libc::sockaddr) -> Option<IpAddr> {
    match (*address).sa_family as i32 {
        libc::AF_INET => {
            let address = &*(address as *const libc::sockaddr_in);
            Some(IpAddr::from(std::net::Ipv4Addr::from(u32::from_be(address.sin_addr.s_addr))))
        }
        libc::AF_INET6 => {
            let address = &*(address as *const libc::sockaddr_in6);
            Some(IpAddr::from(address.sin6_addr.s6_addr))
        }
        _ => None,
    }
}

/// Whether `link` is the cable to a computer, the USB gadget's interface.
pub fn is_usb_gadget(link: &Link) -> bool {
    is_usb_gadget_iface(&link.name)
}

/// Whether the computer at the end of the USB cable gives the device its internet through it:
/// an address its DHCP handed the cable (as Internet Sharing does), not the link-local one a
/// plain connection to Gizlet Desktop has. Gizlet Desktop's relay is the other way
/// ([`crate::usb_relay`]).
pub fn usb_routable(links: &[Link]) -> bool {
    links.iter().any(|link| is_usb_gadget(link) && link.addresses.iter().any(routable))
}

fn is_usb_gadget_iface(name: &str) -> bool {
    if name == "usb0" {
        return true;
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(uevent) = std::fs::read_to_string(std::path::Path::new("/sys/class/net").join(name).join("uevent")) {
            return uevent.lines().any(|line| line == "DEVTYPE=gadget");
        }
    }
    false
}

fn routable_for(name: &str, address: &IpAddr) -> bool {
    if routable(address) {
        return true;
    }
    matches!(address, IpAddr::V4(v4) if v4.is_link_local() && is_usb_gadget_iface(name))
}

fn routable(address: &IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => !address.is_loopback() && !address.is_link_local() && !address.is_unspecified(),
        IpAddr::V6(address) => {
            !address.is_loopback() && !address.is_unspecified() && address.segments()[0] & 0xffc0 != 0xfe80
        }
    }
}

#[cfg(target_os = "linux")]
fn connection(name: &str) -> u64 {
    std::fs::read_to_string(std::path::Path::new("/sys/class/net").join(name).join("carrier_changes"))
        .ok().and_then(|count| count.trim().parse().ok()).unwrap_or(0)
}

#[cfg(all(unix, not(target_os = "linux")))]
fn connection(_name: &str) -> u64 {
    0
}

/// What carries an interface, or None for a virtual one the device does not
/// reach the network through, such as a VPN tunnel or a container bridge.
#[cfg(target_os = "linux")]
fn kind(name: &str, point_to_point: bool) -> Option<Kind> {
    let dir = std::path::Path::new("/sys/class/net").join(name);
    let virtual_link = ["veth", "docker", "virbr", "br-", "dummy", "wg", "tailscale", "zt"];
    // A host bridge such as br0 carries the host's address and stays; container
    // and VM bridges are named apart.
    if dir.join("tun_flags").exists() || virtual_link.iter().any(|prefix| name.starts_with(prefix)) {
        return None;
    }
    if dir.join("wireless").exists() || dir.join("phy80211").exists() {
        return Some(Kind::Wifi);
    }
    let driver = std::fs::read_link(dir.join("device/driver")).ok()
        .and_then(|path| path.file_name().map(|name| name.to_string_lossy().into_owned()));
    let modem = matches!(driver.as_deref(), Some("qmi_wwan" | "cdc_mbim" | "huawei_cdc_ncm" | "option"));
    if modem || name.starts_with("wwan") || name.starts_with("ppp") || point_to_point {
        return Some(Kind::Cellular);
    }
    if driver.is_some() {
        return Some(Kind::Ethernet);
    }
    Some(Kind::Other)
}

#[cfg(all(unix, not(target_os = "linux")))]
fn kind(name: &str, point_to_point: bool) -> Option<Kind> {
    let virtual_link = ["utun", "awdl", "llw", "bridge", "anpi", "gif", "stf", "ap"];
    if point_to_point || virtual_link.iter().any(|prefix| name.starts_with(prefix)) {
        return None;
    }
    Some(Kind::Other)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(name: &str, kind: Kind, address: &str) -> Link {
        Link { name: name.into(), kind, addresses: vec![address.parse().unwrap()], connection: 1 }
    }

    #[test]
    fn the_cable_carries_internet_only_with_an_address_the_computer_gave_it() {
        assert!(!usb_routable(&[link("usb0", Kind::Ethernet, "169.254.12.7")]), "a plain connection");
        assert!(usb_routable(&[link("usb0", Kind::Ethernet, "192.168.2.3")]), "the computer's DHCP");
        assert!(!usb_routable(&[link("wlan0", Kind::Wifi, "192.168.1.20")]));
    }

    #[test]
    fn the_key_follows_connections_and_addresses() {
        let wifi = link("wlan0", Kind::Wifi, "192.168.1.20");
        let same = key(std::slice::from_ref(&wifi));
        assert_eq!(key(std::slice::from_ref(&wifi)), same);
        assert_ne!(key(&[link("wlan0", Kind::Wifi, "10.0.0.8")]), same, "another network");
        assert_ne!(key(&[wifi.clone(), link("eth0", Kind::Ethernet, "10.1.0.2")]), same, "a cable plugged in");
        assert_ne!(key(&[Link { connection: 2, ..wifi }]), same, "another network with the same address");
        assert_ne!(key(&[]), same, "offline");
    }

    #[test]
    fn shows_ipv4_first_and_skips_link_local_addresses() {
        let link = Link {
            name: "eth0".into(),
            kind: Kind::Ethernet,
            addresses: vec!["2001:db8::2".parse().unwrap(), "192.0.2.4".parse().unwrap()],
            connection: 0,
        };
        assert_eq!(link.address(), "192.0.2.4".parse().ok());
        assert!(!routable(&"169.254.3.1".parse().unwrap()));
        assert!(!routable(&"fe80::1".parse().unwrap()));
        assert!(routable(&"2001:db8::2".parse().unwrap()));
        assert!(routable_for("usb0", &"169.254.42.10".parse().unwrap()));
        assert!(!routable_for("eth0", &"169.254.42.10".parse().unwrap()));

        let usb = Link {
            name: "usb0".into(),
            kind: Kind::Ethernet,
            addresses: vec!["169.254.42.10".parse().unwrap(), "192.168.2.5".parse().unwrap()],
            connection: 1,
        };
        assert_eq!(usb.address(), "192.168.2.5".parse().ok());
        let usb_ll_only = Link {
            name: "usb0".into(),
            kind: Kind::Ethernet,
            addresses: vec!["169.254.42.10".parse().unwrap()],
            connection: 1,
        };
        assert_eq!(usb_ll_only.address(), "169.254.42.10".parse().ok());
    }
}
