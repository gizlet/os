//! The device's network connections: which interfaces carry an address, what
//! kind they are, and a fingerprint that changes when the device joins another network.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::net::IpAddr;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// Monotonic timestamp that continues advancing across kernel suspend-to-RAM
/// (`CLOCK_BOOTTIME` on Linux; falls back to process-monotonic `Instant` elsewhere).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BootInstant(Duration);

impl BootInstant {
    pub fn now() -> Self {
        Self(boottime_duration())
    }

    pub const fn from_duration(d: Duration) -> Self {
        Self(d)
    }

    pub const fn from_millis(ms: u64) -> Self {
        Self(Duration::from_millis(ms))
    }

    pub fn elapsed(self) -> Duration {
        Self::now().saturating_duration_since(self)
    }

    pub fn saturating_duration_since(self, earlier: Self) -> Duration {
        self.0.saturating_sub(earlier.0)
    }

    pub fn checked_add(self, duration: Duration) -> Option<Self> {
        self.0.checked_add(duration).map(Self)
    }

    pub fn checked_sub(self, duration: Duration) -> Option<Self> {
        self.0.checked_sub(duration).map(Self)
    }

    pub const fn as_secs_f64(self) -> f64 {
        self.0.as_secs_f64()
    }
}

impl std::ops::Add<Duration> for BootInstant {
    type Output = Self;

    fn add(self, rhs: Duration) -> Self::Output {
        Self(self.0.saturating_add(rhs))
    }
}

impl std::ops::AddAssign<Duration> for BootInstant {
    fn add_assign(&mut self, rhs: Duration) {
        self.0 = self.0.saturating_add(rhs);
    }
}

impl std::ops::Sub<Duration> for BootInstant {
    type Output = Self;

    fn sub(self, rhs: Duration) -> Self::Output {
        Self(self.0.saturating_sub(rhs))
    }
}

impl std::ops::SubAssign<Duration> for BootInstant {
    fn sub_assign(&mut self, rhs: Duration) {
        self.0 = self.0.saturating_sub(rhs);
    }
}

/// Fixed positive bias added to [`BootInstant`] readings so subtracting durations
/// (such as `BootInstant::now() - Duration::from_secs(900)` shortly after boot or
/// process start) never saturates at zero.
const BOOTTIME_BIAS: Duration = Duration::from_secs(10 * 365 * 24 * 3600);

#[cfg(target_os = "linux")]
fn clock_duration(clock_id: libc::clockid_t) -> Duration {
    unsafe {
        let mut ts: libc::timespec = std::mem::zeroed();
        if libc::clock_gettime(clock_id, &mut ts) != 0 || ts.tv_sec < 0 {
            return Duration::ZERO;
        }
        Duration::new(ts.tv_sec as u64, ts.tv_nsec.clamp(0, 999_999_999) as u32)
    }
}

#[cfg(target_os = "linux")]
fn boottime_duration() -> Duration {
    BOOTTIME_BIAS.saturating_add(clock_duration(libc::CLOCK_BOOTTIME))
}

#[cfg(not(target_os = "linux"))]
fn boottime_duration() -> Duration {
    static ORIGIN: OnceLock<std::time::Instant> = OnceLock::new();
    BOOTTIME_BIAS.saturating_add(ORIGIN.get_or_init(std::time::Instant::now).elapsed())
}

#[cfg(target_os = "linux")]
fn clock_pair_ms() -> (u64, u64) {
    let boot = clock_duration(libc::CLOCK_BOOTTIME).as_millis() as u64;
    let mono = clock_duration(libc::CLOCK_MONOTONIC).as_millis() as u64;
    (boot, mono)
}

#[cfg(not(target_os = "linux"))]
fn clock_pair_ms() -> (u64, u64) {
    let ms = boottime_duration().as_millis() as u64;
    (ms, ms)
}

const SUSPEND_JUMP_MS: u64 = 2_000;
const NET_CHECK_INTERVAL_MS: u64 = 500;

struct EpochTracker {
    generation: u64,
    suspend_generation: u64,
    last_suspend_offset_ms: u64,
    last_net_key: u64,
    last_net_check_boot_ms: u64,
}

impl EpochTracker {
    fn new(boot_ms: u64, mono_ms: u64, net_key: u64) -> Self {
        Self {
            generation: 1,
            suspend_generation: 1,
            last_suspend_offset_ms: boot_ms.saturating_sub(mono_ms),
            last_net_key: net_key,
            last_net_check_boot_ms: boot_ms,
        }
    }

    fn advance(
        &mut self,
        boot_ms: u64,
        mono_ms: u64,
        force_net_check: bool,
        read_net_key: impl FnOnce() -> u64,
    ) -> (u64, u64) {
        let suspend_offset_ms = boot_ms.saturating_sub(mono_ms);
        if suspend_offset_ms.saturating_sub(self.last_suspend_offset_ms) >= SUSPEND_JUMP_MS {
            self.last_suspend_offset_ms = suspend_offset_ms;
            self.suspend_generation = self.suspend_generation.wrapping_add(1).max(1);
            self.generation = self.generation.wrapping_add(1).max(1);
            self.last_net_key = read_net_key();
            self.last_net_check_boot_ms = boot_ms;
            return (self.generation, self.suspend_generation);
        }
        if force_net_check || boot_ms.saturating_sub(self.last_net_check_boot_ms) >= NET_CHECK_INTERVAL_MS {
            let net_key = read_net_key();
            self.last_net_check_boot_ms = boot_ms;
            if net_key != self.last_net_key {
                self.last_net_key = net_key;
                self.generation = self.generation.wrapping_add(1).max(1);
            }
        }
        (self.generation, self.suspend_generation)
    }
}

fn epoch_tracker() -> &'static Mutex<EpochTracker> {
    static TRACKER: OnceLock<Mutex<EpochTracker>> = OnceLock::new();
    TRACKER.get_or_init(|| {
        let (boot_ms, mono_ms) = clock_pair_ms();
        Mutex::new(EpochTracker::new(boot_ms, mono_ms, key(&links())))
    })
}

/// Monotonic generation that advances whenever the kernel resumes from
/// suspend-to-RAM (`CLOCK_BOOTTIME - CLOCK_MONOTONIC` jump >= 2 s) or the
/// active network link fingerprint ([`key`]) changes. Safe to query from any
/// process without IPC or background threads.
pub fn epoch() -> u64 {
    let (boot_ms, mono_ms) = clock_pair_ms();
    epoch_tracker()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .advance(boot_ms, mono_ms, false, || key(&links()))
        .0
}

/// Like [`epoch`], bypassing the 500 ms interface-scan throttle so transport
/// errors immediately observe a link change that just happened.
pub fn refresh_epoch() -> u64 {
    let (boot_ms, mono_ms) = clock_pair_ms();
    epoch_tracker()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .advance(boot_ms, mono_ms, true, || key(&links()))
        .0
}

/// Monotonic generation that advances only when the kernel resumes from
/// suspend-to-RAM (`CLOCK_BOOTTIME - CLOCK_MONOTONIC` jump >= 2 s).
pub fn suspend_epoch() -> u64 {
    let (boot_ms, mono_ms) = clock_pair_ms();
    epoch_tracker()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .advance(boot_ms, mono_ms, false, || key(&links()))
        .1
}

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
        self.addresses.iter().copied().min_by_key(address_rank)
    }
}

/// Reachability priority for LAN reporting and UI display: routable IPv4 first (0),
/// IPv4 link-local such as direct-cable `usb0` next (1), and IPv6 last (2).
pub fn address_rank(address: &IpAddr) -> u8 {
    match address {
        IpAddr::V4(v4) if !v4.is_link_local() => 0,
        IpAddr::V4(_) => 1,
        IpAddr::V6(_) => 2,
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

/// The connected interfaces, physical routable ones first, in a stable order.
/// Loopback, tunnels such as Tailscale's, container and VM bridges and link-local
/// addresses (except IPv4 link-local on USB gadget links such as `usb0`) are left out.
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
    sort_links(&mut links);
    links
}

#[cfg(any(unix, test))]
fn sort_links(links: &mut [Link]) {
    for link in links.iter_mut() {
        link.addresses.sort();
    }
    links.sort_by(|a, b| {
        (a.kind == Kind::Other, !a.addresses.iter().any(is_routable), &a.name)
            .cmp(&(b.kind == Kind::Other, !b.addresses.iter().any(is_routable), &b.name))
    });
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
/// (`gizlet_usb_link::usb_relay`).
pub fn usb_routable(links: &[Link]) -> bool {
    links.iter().any(|link| is_usb_gadget(link) && link.addresses.iter().any(is_routable))
}

/// Whether `address` on `link` is reachable by peers: any routable IPv4 or
/// global IPv6 address, plus IPv4 link-local (`169.254.0.0/16`) on a USB
/// gadget link (`usb0`).
pub fn is_reachable_for(link: &Link, address: &IpAddr) -> bool {
    routable_for(&link.name, address)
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
    if is_routable(address) {
        return true;
    }
    matches!(address, IpAddr::V4(v4) if v4.is_link_local() && is_usb_gadget_iface(name))
}

/// Whether `address` is routable (not loopback, unspecified, or link-local).
pub fn is_routable(address: &IpAddr) -> bool {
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
        assert!(!is_routable(&"169.254.3.1".parse().unwrap()));
        assert!(!is_routable(&"fe80::1".parse().unwrap()));
        assert!(is_routable(&"2001:db8::2".parse().unwrap()));
        assert!(routable_for("usb0", &"169.254.42.10".parse().unwrap()));
        assert!(!routable_for("eth0", &"169.254.42.10".parse().unwrap()));

        let usb = Link {
            name: "usb0".into(),
            kind: Kind::Ethernet,
            addresses: vec!["169.254.42.10".parse().unwrap(), "192.168.2.5".parse().unwrap()],
            connection: 1,
        };
        assert_eq!(usb.address(), "192.168.2.5".parse().ok());
        assert!(is_reachable_for(&usb, &"169.254.42.10".parse().unwrap()));
        assert!(!is_reachable_for(&link, &"169.254.42.10".parse().unwrap()));
        assert_eq!(address_rank(&"192.168.2.5".parse().unwrap()), 0);
        assert_eq!(address_rank(&"169.254.42.10".parse().unwrap()), 1);
        assert_eq!(address_rank(&"2001:db8::2".parse().unwrap()), 2);

        let usb_ll_only = Link {
            name: "usb0".into(),
            kind: Kind::Ethernet,
            addresses: vec!["169.254.42.10".parse().unwrap()],
            connection: 1,
        };
        assert_eq!(usb_ll_only.address(), "169.254.42.10".parse().ok());

        // When both Wi-Fi and link-local-only USB are up, routable Wi-Fi sorts first.
        let mut both = vec![
            usb_ll_only.clone(),
            Link {
                name: "wlan0".into(),
                kind: Kind::Wifi,
                addresses: vec!["192.168.1.50".parse().unwrap()],
                connection: 1,
            },
        ];
        sort_links(&mut both);
        assert_eq!(both[0].name, "wlan0");
        assert_eq!(both[1].name, "usb0");

        // When USB is the only active link, it remains first with its AutoIP.
        let mut usb_only = vec![usb_ll_only];
        sort_links(&mut usb_only);
        assert_eq!(usb_only[0].name, "usb0");
        assert_eq!(usb_only[0].address(), "169.254.42.10".parse().ok());
    }

    #[test]
    fn boot_instant_arithmetic_is_monotonic_and_saturating() {
        let t0 = BootInstant::from_millis(10_000);
        let t1 = t0 + Duration::from_secs(30);
        assert_eq!(t1.saturating_duration_since(t0), Duration::from_secs(30));
        assert_eq!(t0.saturating_duration_since(t1), Duration::ZERO);
        assert_eq!(t1 - Duration::from_secs(30), t0);
        assert_eq!(t0.checked_sub(Duration::from_secs(20)), None);
        assert_eq!(t0 - Duration::from_secs(20), BootInstant::from_millis(0));
    }

    #[test]
    fn epoch_tracker_advances_on_suspend_and_network_changes() {
        let mut tracker = EpochTracker::new(10_000, 10_000, 100);
        // Minor clock-read jitter (< 2s) and within throttle window: no change, no net scan.
        let (g, sg) = tracker.advance(10_200, 10_195, false, || panic!("throttled"));
        assert_eq!((g, sg), (1, 1));

        // After throttle interval on the same network: rescans net key, no bump.
        let (g, sg) = tracker.advance(10_600, 10_598, false, || 100);
        assert_eq!((g, sg), (1, 1));

        // Network key changes (e.g. Wi-Fi roam or carrier_changes bump): generation bumps, suspend does not.
        let (g, sg) = tracker.advance(11_200, 11_198, false, || 200);
        assert_eq!((g, sg), (2, 1));

        // Force check inside throttle window catches immediate link switch.
        let (g, sg) = tracker.advance(11_300, 11_298, true, || 300);
        assert_eq!((g, sg), (3, 1));

        // Kernel suspends for 1 hour: boottime advances +3_600_000 ms while monotonic stays frozen.
        let (g, sg) = tracker.advance(3_611_350, 11_348, false, || 0);
        assert_eq!((g, sg), (4, 2));

        // Wi-Fi reconnects 1 s after wake: generation advances again to 5, suspend stays 2.
        let (g, sg) = tracker.advance(3_612_350, 12_348, false, || 400);
        assert_eq!((g, sg), (5, 2));
    }
}
