//! Looks up the device's public IP, location and Gizlet origin.
//!
//! The public IP belongs to the network the device is on, so a complete answer
//! is kept until the device's connections or addresses change, or for at most
//! [`MAX_AGE`], as the router's own address can change behind them. An
//! incomplete one, as while the network comes up, is looked up again after [`RETRY`].

use crate::network;
use serde::Deserialize;
use std::{collections::BTreeMap, fs, net::IpAddr, path::{Path, PathBuf}};
use std::process::Command;
use std::sync::{mpsc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

pub(crate) const CANONICAL: &str = "https://gizlet.io";
pub const DEFAULT_HOST: &str = "gizlet.io";
const TXT_HOST: &str = "sites.gizlet.io";
const IPIP: &str = "https://myip.ipip.net/json";
const MYIP: &str = "https://api.myip.la/en?json";
/// How soon an incomplete lookup is tried again on the same network.
pub const RETRY: Duration = Duration::from_secs(30);
/// How long a complete lookup holds on the same network.
pub const MAX_AGE: Duration = Duration::from_secs(60 * 60);
const MIRRORS_MAX_AGE: Duration = Duration::from_secs(60 * 60);
const RESOLVERS: [&str; 2] = [
    "https://doh.pub/dns-query?name=sites.gizlet.io&type=TXT",
    "https://cloudflare-dns.com/dns-query?name=sites.gizlet.io&type=TXT",
];
static CURRENT: Mutex<Option<Selection>> = Mutex::new(None);
static LOOKUP: Mutex<()> = Mutex::new(());

#[derive(Clone)]
pub struct Selection {
    pub ip: Option<IpAddr>,
    pub region: Option<String>,
    pub time_zone: Option<String>,
    mirrors: MirrorTable,
    /// The [`network::key`] of the network this was looked up on.
    network: u64,
    /// The IP, its location and the mirror table were all found.
    complete: bool,
    checked: Instant,
}

impl Selection {
    pub fn host(&self) -> &str {
        self.mirrors.host(self.region.as_deref())
    }

    pub fn mirrors(&self) -> &MirrorTable {
        &self.mirrors
    }

    /// Was looked up on the network `network` identifies.
    pub fn is_on(&self, network: u64) -> bool {
        self.network == network
    }

    /// Still describes the network `network` identifies.
    pub fn holds_on(&self, network: u64) -> bool {
        self.network == network && self.checked.elapsed() < if self.complete { MAX_AGE } else { RETRY }
    }

    pub(crate) fn origin(&self) -> String {
        format!("https://{}", self.host())
    }
}

/// The selection for the network the device is on now.
pub fn selection() -> Selection {
    selection_on(&crate::apps::prefix(), network::key(&network::links()), Refresh::Cached)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Refresh {
    Cached,
    Address,
    Mirrors,
}

pub fn cached_on(network: u64) -> Option<Selection> {
    CURRENT.lock().unwrap().as_ref().filter(|selection| selection.holds_on(network)).cloned()
}

pub fn selection_on(prefix: &Path, network: u64, refresh: Refresh) -> Selection {
    refresh_selection(network, refresh != Refresh::Cached, || {
        thread::scope(|scope| {
            let mirrors = scope.spawn(|| MirrorTable::refresh(prefix, refresh == Refresh::Mirrors, discover_mirrors));
            let address = race_addresses(
                || request::<IpipResponse>(IPIP, "application/json").and_then(IpipResponse::address),
                || request::<MyIpAddress>(MYIP, "application/json").map(MyIpAddress::address),
            );
            let time_zone = address.ip.and_then(time_zone_for);
            let (mirrors, mirrors_current) = mirrors.join().unwrap();
            select(address, network, time_zone, mirrors, mirrors_current)
        })
    })
}

fn refresh_selection(network: u64, refresh: bool, lookup: impl FnOnce() -> Selection) -> Selection {
    let _lookup = LOOKUP.lock().unwrap();
    if let Some(selection) = (!refresh).then(|| cached_on(network)).flatten() {
        return selection;
    }
    let selection = lookup();
    *CURRENT.lock().unwrap() = Some(selection.clone());
    selection
}

pub(crate) fn origin() -> String {
    selection().origin()
}

fn select(address: Address, network: u64, time_zone: Option<String>, mirrors: MirrorTable, mirrors_current: bool) -> Selection {
    let complete = address.ip.is_some() && address.country_code.is_some() && mirrors_current && time_zone.is_some();
    let region = address.country_code.map(|code| code.to_ascii_lowercase());
    Selection { ip: address.ip, region, time_zone, mirrors, network, complete, checked: Instant::now() }
}

fn race_addresses(
    ipip: impl FnOnce() -> Option<Address> + Send + 'static,
    myip: impl FnOnce() -> Option<Address> + Send + 'static,
) -> Address {
    let (send, receive) = mpsc::channel();
    let ipip_send = send.clone();
    thread::spawn(move || {
        let _ = ipip_send.send(ipip());
    });
    thread::spawn(move || {
        let _ = send.send(myip());
    });

    let mut fallback = Address::default();
    for address in receive.into_iter().flatten() {
        if address.ip.is_some() && address.country_code.is_some() {
            return address;
        }
        if address.completeness() > fallback.completeness() {
            fallback = address;
        }
    }
    fallback
}

fn discover_mirrors() -> Option<MirrorTable> {
    RESOLVERS.into_iter().find_map(|url| request::<DnsResponse>(url, "application/dns-json")?.mirrors())
}

#[derive(Deserialize)]
struct IpGuideAddress {
    ip: IpAddr,
    location: IpGuideLocation,
}

#[derive(Deserialize)]
struct IpGuideLocation {
    timezone: Option<String>,
}

impl IpGuideAddress {
    fn time_zone(self, ip: IpAddr) -> Option<String> {
        (self.ip == ip).then_some(self.location.timezone).flatten()
    }
}

fn time_zone_for(ip: IpAddr) -> Option<String> {
    request::<IpGuideAddress>(&format!("https://ip.guide/{ip}"), "application/json")?.time_zone(ip)
}

fn request<T: serde::de::DeserializeOwned>(url: &str, accept: &str) -> Option<T> {
    let response = Command::new("curl")
        .args(["-q", "-fsS", "--proto", "=https", "--connect-timeout", "2",
            "--max-time", "3", "--max-filesize", "32768", "-H", &format!("Accept: {accept}"), "--", url])
        .output().ok()?;
    if !response.status.success() {
        return None;
    }
    serde_json::from_slice(&response.stdout).ok()
}

#[derive(Default)]
struct Address {
    ip: Option<IpAddr>,
    country_code: Option<String>,
}

impl Address {
    fn completeness(&self) -> (bool, bool) {
        (self.ip.is_some(), self.country_code.is_some())
    }
}

#[derive(Deserialize)]
struct MyIpAddress {
    ip: Option<String>,
    location: Option<Location>,
}

impl MyIpAddress {
    fn address(self) -> Address {
        let location = self.location.unwrap_or_default();
        Address {
            ip: self.ip.and_then(|ip| ip.parse().ok()),
            country_code: location.country_code
                .filter(|code| code.len() == 2 && code.bytes().all(|byte| byte.is_ascii_alphabetic()))
                .map(|code| code.to_ascii_uppercase()),
        }
    }
}

#[derive(Default, Deserialize)]
struct Location {
    country_code: Option<String>,
}

#[derive(Deserialize)]
struct IpipResponse {
    ret: String,
    data: Option<IpipAddress>,
}

#[derive(Deserialize)]
struct IpipAddress {
    ip: Option<String>,
    #[serde(default)]
    location: Vec<String>,
}

impl IpipResponse {
    fn address(self) -> Option<Address> {
        if self.ret != "ok" {
            return None;
        }
        let data = self.data?;
        let country = data.location.first().and_then(|name| country_name(name));
        let country = match country {
            Some("中国") => data.location.get(1)
                .and_then(|region| china_region(region.trim()))
                .or(country),
            other => other,
        };
        Some(Address {
            ip: data.ip.and_then(|ip| ip.parse().ok()),
            country_code: country.and_then(ipip_region_code).map(str::to_owned),
        })
    }
}

fn country_name(name: &str) -> Option<&str> {
    let name = name.trim();
    (!name.is_empty() && !name.chars().any(char::is_control)).then_some(name)
}

fn china_region(name: &str) -> Option<&'static str> {
    match name {
        "香港" | "中国香港" | "香港特别行政区" | "中国香港特别行政区" => Some("中国香港特别行政区"),
        "澳门" | "中国澳门" | "澳门特别行政区" | "中国澳门特别行政区" => Some("中国澳门特别行政区"),
        "台湾" | "中国台湾" | "台湾省" | "中国台湾省" => Some("台湾"),
        _ => None,
    }
}

fn ipip_region_code(name: &str) -> Option<&'static str> {
    let name = china_region(name).unwrap_or(name);
    let name = match name {
        "中国大陆" => "中国",
        "波黑" => "波斯尼亚和黑塞哥维那",
        "刚果民主共和国" | "刚果(金)" => "刚果（金）",
        "刚果共和国" | "刚果(布)" => "刚果（布）",
        "多米尼加" => "多米尼加共和国",
        "马其顿" => "北马其顿",
        "巴勒斯坦" => "巴勒斯坦领土",
        other => other,
    };
    include_str!("territories.tsv").lines().find_map(|line| {
        let (code, names) = line.split_once('\t')?;
        let (chinese, english) = names.split_once('\t')?;
        (chinese == name || english.eq_ignore_ascii_case(name)).then_some(code)
    })
}

#[derive(Deserialize)]
struct DnsResponse {
    #[serde(rename = "Status")]
    status: u16,
    #[serde(rename = "TC", default)]
    truncated: bool,
    #[serde(rename = "Answer", default)]
    answers: Vec<Answer>,
}

#[derive(Deserialize)]
struct Answer {
    name: String,
    #[serde(rename = "type")]
    kind: u16,
    data: String,
}

#[derive(Clone, Default)]
pub struct MirrorTable {
    text: String,
    domains: BTreeMap<String, String>,
}

impl MirrorTable {
    fn parse(text: String) -> Option<Self> {
        let mut domains = BTreeMap::new();
        for entry in text.split([',', ';', '\n']).map(str::trim).filter(|entry| !entry.is_empty()) {
            let (code, domain) = entry.split_once(':')?;
            let code = code.trim().to_ascii_lowercase();
            if code.len() != 2 || !code.bytes().all(|byte| byte.is_ascii_lowercase()) {
                return None;
            }
            if domains.insert(code, mirror_domain(domain)?).is_some() {
                return None;
            }
        }
        Some(Self { text, domains })
    }

    fn host(&self, region: Option<&str>) -> &str {
        region.and_then(|region| self.domains.get(region)).map(String::as_str)
            .filter(|host| !host.is_empty()).unwrap_or(DEFAULT_HOST)
    }

    pub fn hosts(&self) -> Vec<&str> {
        let mut hosts: Vec<_> = self.domains.values().map(String::as_str)
            .filter(|host| !host.is_empty() && *host != DEFAULT_HOST).collect();
        hosts.sort_unstable();
        hosts.dedup();
        hosts.insert(0, DEFAULT_HOST);
        hosts
    }

    fn path(prefix: &Path) -> PathBuf {
        prefix.join("device/settings/mirrors.txt")
    }

    fn read(path: &Path) -> Option<(Self, bool)> {
        use std::io::Read;

        let file = fs::File::open(path).ok()?;
        let fresh = file.metadata().ok().and_then(|meta| meta.modified().ok())
            .and_then(|modified| SystemTime::now().duration_since(modified).ok())
            .is_some_and(|age| age < MIRRORS_MAX_AGE);
        let mut text = String::new();
        file.take(32_769).read_to_string(&mut text).ok()?;
        if text.len() > 32_768 {
            return None;
        }
        Some((Self::parse(text)?, fresh))
    }

    pub fn cached(prefix: &Path) -> Self {
        Self::read(&Self::path(prefix)).map(|(table, _)| table).unwrap_or_default()
    }

    fn refresh(prefix: &Path, force: bool, discover: impl FnOnce() -> Option<Self>) -> (Self, bool) {
        let path = Self::path(prefix);
        let (cached, fresh) = Self::read(&path).unwrap_or_default();
        if fresh && !force {
            return (cached, true);
        }
        let Some(table) = discover() else { return (cached, false) };
        if let Err(error) = crate::write_atomic(&path, table.text.as_bytes()) {
            eprintln!("Gizlet mirror cache: {error}");
        }
        (table, true)
    }
}

impl DnsResponse {
    fn mirrors(&self) -> Option<MirrorTable> {
        if self.status != 0 || self.truncated {
            return None;
        }
        let mut records = self.answers.iter().filter(|answer| {
            answer.kind == 16 && answer.name.trim_end_matches('.').eq_ignore_ascii_case(TXT_HOST)
        });
        let record = &records.next()?.data;
        if records.next().is_some() {
            return None;
        }
        // DoH JSON returns the TXT record as DNS presentation text. Joining the
        // quoted strings preserves tables split across 255-byte TXT segments.
        let table = if record.starts_with('"') {
            let mut table = String::new();
            let mut remaining = record.as_str();
            while let Some(chunk) = remaining.strip_prefix('"') {
                let (part, rest) = chunk.split_once('"')?;
                table.push_str(part);
                remaining = rest.trim_start();
            }
            if !remaining.is_empty() {
                return None;
            }
            table
        } else {
            record.clone()
        };
        MirrorTable::parse(table)
    }
}

pub fn mirror_domain(input: &str) -> Option<String> {
    let domain = input.trim().to_ascii_lowercase();
    if domain.is_empty() {
        return Some(domain);
    }
    if domain.len() > 253 || !domain.contains('.') || !domain.split('.').all(|label| {
        !label.is_empty() && label.len() <= 63 &&
            !label.starts_with('-') && !label.ends_with('-') &&
            label.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    }) || !domain.rsplit('.').next().is_some_and(|label| label.bytes().any(|byte| byte.is_ascii_alphabetic())) {
        return None;
    }
    Some(domain)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mirrors(text: &str) -> MirrorTable {
        MirrorTable::parse(text.into()).unwrap()
    }

    #[test]
    fn the_clock_can_read_the_shared_zone_without_waiting_for_a_lookup() {
        let network = 42;
        let address = || Address { ip: "192.0.2.1".parse().ok(), country_code: Some("CN".into()) };
        refresh_selection(network, false, || select(address(), network, Some("Asia/Shanghai".into()), mirrors(""), true));
        let selection = refresh_selection(network, true, || {
            assert_eq!(cached_on(network).unwrap().time_zone.as_deref(), Some("Asia/Shanghai"));
            select(address(), network, Some("Asia/Shanghai".into()), mirrors("cn: gizlet.cc"), true)
        });
        assert_eq!(selection.host(), "gizlet.cc");
        assert_eq!(refresh_selection(network, false, || panic!("should use cache")).host(), "gizlet.cc");
        assert!(cached_on(network + 1).is_none());
        let mut current = CURRENT.lock().unwrap();
        current.as_mut().unwrap().checked -= MAX_AGE;
        drop(current);
        assert!(cached_on(network).is_none());
        *CURRENT.lock().unwrap() = None;
    }

    #[test]
    fn takes_the_zone_only_from_the_same_ip() {
        let ip = "2001:db8::42".parse().unwrap();
        let parse = || serde_json::from_str::<IpGuideAddress>(r#"{
            "ip":"2001:db8:0:0::42","location":{"timezone":"America/Los_Angeles"}
        }"#).unwrap();
        assert_eq!(parse().time_zone(ip).as_deref(), Some("America/Los_Angeles"));
        assert_eq!(parse().time_zone("192.0.2.1".parse().unwrap()), None);
        let unknown: IpGuideAddress = serde_json::from_str(r#"{
            "ip":"2001:db8::42","location":{"timezone":null}
        }"#).unwrap();
        assert_eq!(unknown.time_zone(ip), None);
    }

    #[test]
    fn keeps_public_ip_and_region_code_when_no_mirror_is_available() {
        let address: MyIpAddress = serde_json::from_str(r#"{
            "ip":"2001:db8::42","location":{"country_code":"jp","country_name":"Japan"}
        }"#).unwrap();
        let selection = select(address.address(), 1, Some("Asia/Tokyo".into()), mirrors("cn: gizlet.cc"), true);
        assert_eq!(selection.ip, "2001:db8::42".parse().ok());
        assert_eq!(selection.region.as_deref(), Some("jp"));
        assert_eq!(selection.host(), "gizlet.io");
        assert_eq!(selection.origin(), "https://gizlet.io");
        assert!(selection.holds_on(1), "a complete answer holds while the network stays");
        assert!(!selection.holds_on(2), "another network needs another lookup");
        let mut aged = selection.clone();
        aged.checked -= RETRY;
        assert!(aged.holds_on(1));
        aged.checked -= MAX_AGE;
        assert!(!aged.holds_on(1), "the router's address may have changed");
    }

    #[test]
    fn uses_region_code_without_name_and_ignores_names_without_a_valid_code() {
        let address: MyIpAddress = serde_json::from_str(r#"{"ip":"not an IP","location":{"country_code":"CN"}}"#).unwrap();
        let selection = select(address.address(), 1, None, mirrors("cn: gizlet.cc"), true);
        assert_eq!(selection.ip, None);
        assert_eq!(selection.region.as_deref(), Some("cn"));
        assert_eq!(selection.host(), "gizlet.cc");
        assert_eq!(selection.origin(), "https://gizlet.cc");

        for response in [
            r#"{"ip":"203.0.113.42"}"#,
            r#"{"ip":"203.0.113.42","location":{"country_code":"invalid","country_name":"China"}}"#,
        ] {
            let address: MyIpAddress = serde_json::from_str(response).unwrap();
            let selection = select(address.address(), 1, None, MirrorTable::default(), false);
            assert_eq!(selection.ip, "203.0.113.42".parse().ok());
            assert_eq!(selection.region, None);
            assert_eq!(selection.host(), "gizlet.io");
            assert_eq!(selection.origin(), "https://gizlet.io");
            assert!(!selection.complete, "found again after RETRY");
        }
    }

    #[test]
    fn looks_up_again_when_the_mirror_table_was_unreadable() {
        let address = Address { ip: "192.0.2.1".parse().ok(), country_code: Some("CN".into()) };
        let mut selection = select(address, 7, Some("Asia/Shanghai".into()), MirrorTable::default(), false);
        assert_eq!(selection.host(), "gizlet.io");
        assert_eq!(selection.origin(), "https://gizlet.io");
        assert!(selection.holds_on(7));
        selection.checked -= RETRY;
        assert!(!selection.holds_on(7));
    }

    #[test]
    fn retries_an_unknown_zone_without_losing_the_ip_or_mirror() {
        let address = Address { ip: "192.0.2.1".parse().ok(), country_code: Some("US".into()) };
        let mut selection = select(address, 7, None, mirrors("us: mirror.test"), true);
        assert_eq!(selection.ip, "192.0.2.1".parse().ok());
        assert_eq!(selection.host(), "mirror.test");
        assert!(selection.holds_on(7));
        selection.checked -= RETRY;
        assert!(!selection.holds_on(7));
    }

    #[test]
    fn maps_ipip_locations_to_mirror_codes() {
        for (location, expected) in [
            (r#"["中国","北京","北京","","联通"]"#, "cn"),
            (r#"["中国香港","香港"]"#, "hk"),
            (r#"["中国","澳门"]"#, "mo"),
            (r#"["台湾"]"#, "tw"),
            (r#"["日本","东京"]"#, "jp"),
            (r#"["美国","加利福尼亚"]"#, "us"),
        ] {
            let response: IpipResponse = serde_json::from_str(&format!(
                r#"{{"ret":"ok","data":{{"ip":"2001:db8::42","location":{location}}}}}"#
            )).unwrap();
            let selection = select(response.address().unwrap(), 1, None, mirrors(&format!("{expected}: mirror.test")), true);
            assert_eq!(selection.ip, "2001:db8::42".parse().ok());
            assert_eq!(selection.region.as_deref(), Some(expected));
            assert_eq!(selection.host(), "mirror.test");
        }
    }

    #[test]
    fn returns_a_complete_result_while_the_other_lookup_is_pending() {
        let (release, wait) = mpsc::channel();
        let result = race_addresses(
            move || {
                if wait.recv_timeout(Duration::from_secs(5)).is_ok() {
                    return None;
                }
                Some(Address { ip: "192.0.2.1".parse().ok(), country_code: Some("CN".into()) })
            },
            || Some(Address { ip: "192.0.2.2".parse().ok(), country_code: Some("JP".into()) }),
        );
        assert!(release.send(()).is_ok());
        assert_eq!(result.country_code.as_deref(), Some("JP"));
    }

    #[test]
    fn keeps_a_partial_result_when_the_other_lookup_fails() {
        let result = race_addresses(
            || {
                let response: IpipResponse = serde_json::from_str(
                    r#"{"ret":"ok","data":{"ip":"203.0.113.42","location":[""]}}"#,
                ).unwrap();
                response.address()
            },
            || None,
        );
        assert_eq!(result.ip, "203.0.113.42".parse().ok());
        assert_eq!(result.country_code, None);
    }

    #[test]
    fn matches_country_in_a_single_txt_table() {
        let response: DnsResponse = serde_json::from_str(r#"{
            "Status":0,"Answer":[{"type":16,"name":"sites.gizlet.io.","data":"\"cn: giz\" \"let.cc, jp: jp.gizlet.io\""}]
        }"#).unwrap();
        let table = response.mirrors().unwrap();
        assert_eq!(table.host(Some("cn")), "gizlet.cc");
        assert_eq!(table.host(Some("jp")), "jp.gizlet.io");
        assert_eq!(table.host(Some("hk")), DEFAULT_HOST);
        assert_eq!(table.host(None), DEFAULT_HOST);
    }

    #[test]
    fn ignores_foreign_names_and_invalid_or_ambiguous_mappings() {
        let mut response = DnsResponse {
            status: 0,
            truncated: false,
            answers: vec![Answer { name: "other.example".into(), kind: 16, data: "cn: other.example".into() }],
        };
        assert!(response.mirrors().is_none());
        response.answers[0].name = TXT_HOST.into();
        response.answers[0].data = "cn: user@mirror.example".into();
        assert!(response.mirrors().is_none());
        response.answers[0].data = "cn: mirror.example, CN: other.example".into();
        assert!(response.mirrors().is_none());
    }

    #[test]
    fn reuses_the_cached_table_for_new_regions_and_keeps_it_when_refresh_fails() {
        let prefix = crate::apps::tests::temp("mirror-catalog");
        let (table, fresh) = MirrorTable::refresh(&prefix, false, || {
            Some(mirrors("CN: Gizlet.CC, jp: jp.gizlet.io, hk: JP.GIZLET.IO, us: gizlet.io"))
        });
        assert!(fresh);
        assert_eq!(table.hosts(), [DEFAULT_HOST, "gizlet.cc", "jp.gizlet.io"]);

        let source = |country: &str, table, fresh| select(
            Address { ip: "203.0.113.42".parse().ok(), country_code: Some(country.into()) },
            7, Some("Asia/Tokyo".into()), table, fresh,
        );
        assert_eq!(source("CN", table, fresh).host(), "gizlet.cc");
        let (table, fresh) = MirrorTable::refresh(&prefix, false, || panic!("should use disk cache"));
        assert!(fresh);
        assert_eq!(source("JP", table, fresh).host(), "jp.gizlet.io");
        let (table, fresh) = MirrorTable::refresh(&prefix, true, || None);
        assert!(!fresh);
        assert_eq!(table.host(Some("jp")), "jp.gizlet.io");

        let path = MirrorTable::path(&prefix);
        fs::File::options().write(true).open(&path).unwrap().set_modified(SystemTime::now() - MIRRORS_MAX_AGE).unwrap();
        let (table, fresh) = MirrorTable::refresh(&prefix, false, || Some(mirrors("jp: new.example")));
        assert!(fresh);
        assert_eq!(table.host(Some("jp")), "new.example");
        assert_eq!(MirrorTable::cached(&prefix).hosts(), [DEFAULT_HOST, "new.example"]);
        let _ = fs::remove_dir_all(prefix);
    }
}
