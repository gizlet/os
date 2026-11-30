//! Selects a Gizlet origin using the device's public IP country and the DNS mirror table.

use serde::Deserialize;
use std::net::IpAddr;
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub(crate) const DEFAULT: &str = "https://sites.gizlet.io";
pub(crate) const CANONICAL: &str = "https://gizlet.io";
const HOST: &str = "sites.gizlet.io";
const COUNTRY: &str = "https://api.myip.la/en?json";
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
    expires: Instant,
}

impl Selection {
    pub fn host(&self) -> &str {
        self.mirror.as_deref().unwrap_or(HOST)
    }

    pub fn is_fresh(&self) -> bool {
        Instant::now() < self.expires
    }

    pub(crate) fn origin(&self) -> String {
        match &self.mirror {
            Some(host) => format!("https://{host}"),
            None => DEFAULT.into(),
        }
    }
}

pub fn selection() -> Selection {
    let mut current = CURRENT.lock().unwrap();
    if let Some(selection) = current.as_ref().filter(|selection| selection.is_fresh()) {
        return selection.clone();
    }
    let address = request(COUNTRY, "application/json").unwrap_or_default();
    let selection = select(address, discover_mirror);
    *current = Some(selection.clone());
    selection
}

pub(crate) fn origin() -> String {
    selection().origin()
}

fn select(address: Address, mirror_for: impl FnOnce(&str) -> Option<String>) -> Selection {
    let ip = address.ip.and_then(|ip| ip.parse().ok());
    let location = address.location.unwrap_or_default();
    let code = location.country_code.filter(|code| code.len() == 2 && code.bytes().all(|byte| byte.is_ascii_alphabetic()))
        .map(|code| code.to_ascii_uppercase());
    let mirror = code.as_deref().and_then(mirror_for);
    let country = code.map(|code| {
        match location.country_name.as_deref().map(str::trim) {
            Some(name) if !name.is_empty() && !name.chars().any(char::is_control) => format!("{name} ({code})"),
            _ => code,
        }
    });
    let ttl = if mirror.is_some() { 300 } else { 30 };
    Selection { ip, country, mirror, expires: Instant::now() + Duration::from_secs(ttl) }
}

fn discover_mirror(country: &str) -> Option<String> {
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

#[derive(Default, Deserialize)]
struct Address {
    ip: Option<String>,
    location: Option<Location>,
}

#[derive(Default, Deserialize)]
struct Location {
    country_code: Option<String>,
    country_name: Option<String>,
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
    fn mirror(&self, country: &str) -> Option<String> {
        let mut records = self.answers.iter().filter(|answer| {
            answer.kind == 16 && answer.name.trim_end_matches('.').eq_ignore_ascii_case(HOST)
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
        let domain = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        mirror_domain(domain).filter(|domain| !domain.is_empty())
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
    fn keeps_public_ip_and_country_when_no_mirror_is_available() {
        let address: Address = serde_json::from_str(r#"{
            "ip":"2001:db8::42","location":{"country_code":"jp","country_name":"Japan"}
        }"#).unwrap();
        let selection = select(address, |country| {
            assert_eq!(country, "JP");
            None
        });
        assert_eq!(selection.ip, "2001:db8::42".parse().ok());
        assert_eq!(selection.country.as_deref(), Some("Japan (JP)"));
        assert_eq!(selection.host(), HOST);
        assert_eq!(selection.origin(), DEFAULT);
    }

    #[test]
    fn uses_country_code_without_name_and_falls_back_when_location_is_missing() {
        let address = serde_json::from_str(r#"{"ip":"not an IP","location":{"country_code":"CN"}}"#).unwrap();
        let selection = select(address, |_| Some("gizlet.cc".into()));
        assert_eq!(selection.ip, None);
        assert_eq!(selection.country.as_deref(), Some("CN"));
        assert_eq!(selection.host(), "gizlet.cc");
        assert_eq!(selection.origin(), "https://gizlet.cc");

        let address = serde_json::from_str(r#"{"ip":"203.0.113.42"}"#).unwrap();
        let selection = select(address, |_| panic!("no country to look up"));
        assert_eq!(selection.ip, "203.0.113.42".parse().ok());
        assert_eq!(selection.country, None);
        assert_eq!(selection.origin(), DEFAULT);
    }

    #[test]
    fn matches_country_in_a_single_txt_table() {
        let response: DnsResponse = serde_json::from_str(r#"{
            "Status":0,"Answer":[{"type":16,"name":"sites.gizlet.io.","data":"\"cn: giz\" \"let.cc, jp: jp.gizlet.io\""}]
        }"#).unwrap();
        assert_eq!(response.mirror("CN").as_deref(), Some("gizlet.cc"));
        assert_eq!(response.mirror("JP").as_deref(), Some("jp.gizlet.io"));
        assert_eq!(response.mirror("HK"), None);
        assert_eq!(response.mirror("TW"), None);
    }

    #[test]
    fn ignores_foreign_names_and_invalid_or_ambiguous_mappings() {
        let mut response = DnsResponse {
            status: 0,
            truncated: false,
            answers: vec![Answer { name: "other.example".into(), kind: 16, data: "cn: other.example".into() }],
        };
        assert_eq!(response.mirror("CN"), None);
        response.answers[0].name = HOST.into();
        response.answers[0].data = "cn: user@mirror.example".into();
        assert_eq!(response.mirror("CN"), None);
        response.answers[0].data = "cn: mirror.example, CN: other.example".into();
        assert_eq!(response.mirror("CN"), None);
    }
}
