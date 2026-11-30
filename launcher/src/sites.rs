//! Selects a Gizlet origin using the device's public IP country and the DNS mirror table.
//!
//! The public IP belongs to the network the device is on, so a complete answer
//! is kept until the device's connections or addresses change, or for at most
//! [`MAX_AGE`], as the router's own address can change behind them. An
//! incomplete one, as while the network comes up, is looked up again after [`RETRY`].

use crate::network;
use serde::Deserialize;
use std::net::IpAddr;
use std::process::Command;
use std::sync::{mpsc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

pub(crate) const CANONICAL: &str = "https://gizlet.io";
const DEFAULT_HOST: &str = "gizlet.io";
const TXT_HOST: &str = "sites.gizlet.io";
const IPIP: &str = "https://myip.ipip.net/json";
const MYIP: &str = "https://api.myip.la/en?json";
/// How soon an incomplete lookup is tried again on the same network.
pub const RETRY: Duration = Duration::from_secs(30);
/// How long a complete lookup holds on the same network.
pub const MAX_AGE: Duration = Duration::from_secs(60 * 60);
const RESOLVERS: [&str; 2] = [
    "https://doh.pub/dns-query?name=sites.gizlet.io&type=TXT",
    "https://cloudflare-dns.com/dns-query?name=sites.gizlet.io&type=TXT",
];
static CURRENT: Mutex<Option<Selection>> = Mutex::new(None);

#[derive(Clone)]
pub struct Selection {
    pub ip: Option<IpAddr>,
    pub country: Option<String>,
    mirror: Option<String>,
    /// The [`network::key`] of the network this was looked up on.
    network: u64,
    /// The IP, its country and the mirror table were all found.
    complete: bool,
    checked: Instant,
}

impl Selection {
    pub fn host(&self) -> &str {
        self.mirror.as_deref().unwrap_or(DEFAULT_HOST)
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
    selection_on(network::key(&network::links()))
}

/// The selection for the network `network` identifies, looked up only when
/// the last one was for another network or incomplete.
pub fn selection_on(network: u64) -> Selection {
    select_on(network, false)
}

pub fn refresh_on(network: u64) -> Selection {
    select_on(network, true)
}

fn select_on(network: u64, refresh: bool) -> Selection {
    cached_selection(&mut CURRENT.lock().unwrap(), network, refresh, || {
        let address = race_addresses(
            || request::<IpipResponse>(IPIP, "application/json").and_then(IpipResponse::address),
            || request::<MyIpAddress>(MYIP, "application/json").map(MyIpAddress::address),
        );
        select(address, network, discover_mirror)
    })
}

fn cached_selection(
    current: &mut Option<Selection>,
    network: u64,
    refresh: bool,
    lookup: impl FnOnce() -> Selection,
) -> Selection {
    if let Some(selection) = current.as_ref().filter(|selection| !refresh && selection.holds_on(network)) {
        return selection.clone();
    }
    let selection = lookup();
    *current = Some(selection.clone());
    selection
}

pub(crate) fn origin() -> String {
    selection().origin()
}

/// `mirror_for` gives the country's mirror, if it has one, or None when the
/// mirror table could not be read.
fn select(address: Address, network: u64, mirror_for: impl FnOnce(&str) -> Option<Option<String>>) -> Selection {
    let mirror = address.country_code.as_deref().and_then(mirror_for);
    let complete = address.ip.is_some() && mirror.is_some();
    let mirror = mirror.flatten();
    let country = match (address.country_name, address.country_code) {
        (Some(name), Some(code)) => Some(format!("{name} ({code})")),
        (name, code) => name.or(code),
    };
    Selection { ip: address.ip, country, mirror, network, complete, checked: Instant::now() }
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

fn discover_mirror(country: &str) -> Option<Option<String>> {
    let response = RESOLVERS.into_iter()
        .find_map(|url| request::<DnsResponse>(url, "application/dns-json")
            .filter(|response| response.status == 0 && !response.truncated))?;
    response.mirror(country)
}

pub fn public_time_zone() -> Option<String> {
    #[derive(Deserialize)]
    struct Address {
        location: Location,
    }

    #[derive(Deserialize)]
    struct Location {
        timezone: String,
    }

    let address: Address = request("https://ip.guide/", "application/json")?;
    Some(address.location.timezone)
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
    country_name: Option<String>,
}

impl Address {
    fn completeness(&self) -> (bool, bool, bool) {
        (self.ip.is_some(), self.country_code.is_some(), self.country_name.is_some())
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
            country_name: location.country_name.as_deref().and_then(country_name).map(str::to_owned),
        }
    }
}

#[derive(Default, Deserialize)]
struct Location {
    country_code: Option<String>,
    country_name: Option<String>,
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
        let territory = country.and_then(ipip_territory);
        Some(Address {
            ip: data.ip.and_then(|ip| ip.parse().ok()),
            country_code: territory.map(|(code, _)| code.into()),
            country_name: territory.map(|(_, name)| name).or(country).map(str::to_owned),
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

fn ipip_territory(name: &str) -> Option<(&'static str, &'static str)> {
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
        (chinese == name || english.eq_ignore_ascii_case(name)).then_some((code, english))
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

impl DnsResponse {
    /// The country's mirror, Some(None) when the table has no entry for it,
    /// or None when the table is missing, malformed or ambiguous.
    fn mirror(&self, country: &str) -> Option<Option<String>> {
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
        let mut matches = table.split([',', ';', '\n']).filter_map(|entry| {
            let (code, domain) = entry.split_once(':')?;
            code.trim().eq_ignore_ascii_case(country).then_some(domain)
        });
        let Some(domain) = matches.next() else { return Some(None) };
        if matches.next().is_some() {
            return None;
        }
        mirror_domain(domain).map(|domain| Some(domain).filter(|domain| !domain.is_empty()))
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

    #[test]
    fn manual_refresh_replaces_a_fresh_cached_fallback() {
        let address = || Address { ip: "192.0.2.1".parse().ok(), country_code: Some("CN".into()), country_name: None };
        let mut current = Some(select(address(), 1, |_| Some(None)));
        assert_eq!(cached_selection(&mut current, 1, false, || panic!("should use cache")).host(), "gizlet.io");

        let selection = cached_selection(&mut current, 1, true, || select(address(), 1, |country| {
            assert_eq!(country, "CN");
            Some(Some("gizlet.cc".into()))
        }));
        assert_eq!(selection.host(), "gizlet.cc");
        assert_eq!(cached_selection(&mut current, 1, false, || panic!("should use cache")).host(), "gizlet.cc");
    }

    #[test]
    fn keeps_public_ip_and_country_when_no_mirror_is_available() {
        let address: MyIpAddress = serde_json::from_str(r#"{
            "ip":"2001:db8::42","location":{"country_code":"jp","country_name":"Japan"}
        }"#).unwrap();
        let selection = select(address.address(), 1, |country| {
            assert_eq!(country, "JP");
            Some(None)
        });
        assert_eq!(selection.ip, "2001:db8::42".parse().ok());
        assert_eq!(selection.country.as_deref(), Some("Japan (JP)"));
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
    fn uses_country_code_without_name_and_falls_back_when_location_is_missing() {
        let address: MyIpAddress = serde_json::from_str(r#"{"ip":"not an IP","location":{"country_code":"CN"}}"#).unwrap();
        let selection = select(address.address(), 1, |_| Some(Some("gizlet.cc".into())));
        assert_eq!(selection.ip, None);
        assert_eq!(selection.country.as_deref(), Some("CN"));
        assert_eq!(selection.host(), "gizlet.cc");
        assert_eq!(selection.origin(), "https://gizlet.cc");

        let address: MyIpAddress = serde_json::from_str(r#"{"ip":"203.0.113.42"}"#).unwrap();
        let selection = select(address.address(), 1, |_| panic!("no country to look up"));
        assert_eq!(selection.ip, "203.0.113.42".parse().ok());
        assert_eq!(selection.country, None);
        assert_eq!(selection.host(), "gizlet.io");
        assert_eq!(selection.origin(), "https://gizlet.io");
        assert!(!selection.complete, "found again after RETRY");
    }

    #[test]
    fn looks_up_again_when_the_mirror_table_was_unreadable() {
        let address = Address { ip: "192.0.2.1".parse().ok(), country_code: Some("CN".into()), country_name: None };
        let mut selection = select(address, 7, |_| None);
        assert_eq!(selection.host(), "gizlet.io");
        assert_eq!(selection.origin(), "https://gizlet.io");
        assert!(selection.holds_on(7));
        selection.checked -= RETRY;
        assert!(!selection.holds_on(7));
    }

    #[test]
    fn maps_ipip_locations_to_mirror_codes() {
        for (location, expected) in [
            (r#"["中国","北京","北京","","联通"]"#, "CN"),
            (r#"["中国香港","香港"]"#, "HK"),
            (r#"["中国","澳门"]"#, "MO"),
            (r#"["台湾"]"#, "TW"),
            (r#"["日本","东京"]"#, "JP"),
            (r#"["美国","加利福尼亚"]"#, "US"),
        ] {
            let response: IpipResponse = serde_json::from_str(&format!(
                r#"{{"ret":"ok","data":{{"ip":"2001:db8::42","location":{location}}}}}"#
            )).unwrap();
            let selection = select(response.address().unwrap(), 1, |code| {
                assert_eq!(code, expected);
                Some(Some("mirror.test".into()))
            });
            assert_eq!(selection.ip, "2001:db8::42".parse().ok());
            assert!(selection.country.as_deref().unwrap().ends_with(&format!("({expected})")));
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
                Some(Address { ip: "192.0.2.1".parse().ok(), country_code: Some("CN".into()), country_name: None })
            },
            || Some(Address { ip: "192.0.2.2".parse().ok(), country_code: Some("JP".into()), country_name: None }),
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
        assert_eq!(result.country_name, None);
    }

    #[test]
    fn matches_country_in_a_single_txt_table() {
        let response: DnsResponse = serde_json::from_str(r#"{
            "Status":0,"Answer":[{"type":16,"name":"sites.gizlet.io.","data":"\"cn: giz\" \"let.cc, jp: jp.gizlet.io\""}]
        }"#).unwrap();
        assert_eq!(response.mirror("CN"), Some(Some("gizlet.cc".into())));
        assert_eq!(response.mirror("JP"), Some(Some("jp.gizlet.io".into())));
        assert_eq!(response.mirror("HK"), Some(None), "no entry: the default origin");
        assert_eq!(response.mirror("TW"), Some(None));
    }

    #[test]
    fn ignores_foreign_names_and_invalid_or_ambiguous_mappings() {
        let mut response = DnsResponse {
            status: 0,
            truncated: false,
            answers: vec![Answer { name: "other.example".into(), kind: 16, data: "cn: other.example".into() }],
        };
        assert_eq!(response.mirror("CN"), None, "no table: looked up again");
        response.answers[0].name = TXT_HOST.into();
        response.answers[0].data = "cn: user@mirror.example".into();
        assert_eq!(response.mirror("CN"), None);
        response.answers[0].data = "cn: mirror.example, CN: other.example".into();
        assert_eq!(response.mirror("CN"), None);
    }
}
