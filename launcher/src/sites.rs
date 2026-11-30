//! Selects a Gizlet origin using the device's public IP country and the DNS mirror table.

use serde::Deserialize;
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
static CURRENT: Mutex<Option<(Instant, String)>> = Mutex::new(None);

pub(crate) fn origin() -> String {
    let mut current = CURRENT.lock().unwrap();
    if let Some((expires, origin)) = current.as_ref() {
        if Instant::now() < *expires {
            return origin.clone();
        }
    }
    let origin = discover();
    let ttl = if origin.is_some() { 300 } else { 30 };
    let origin = origin.unwrap_or_else(|| DEFAULT.into());
    *current = Some((Instant::now() + Duration::from_secs(ttl), origin.clone()));
    origin
}

fn discover() -> Option<String> {
    let address: Address = request(COUNTRY, "application/json")?;
    let country = address.location.country_code;
    if country.len() != 2 || !country.bytes().all(|byte| byte.is_ascii_alphabetic()) {
        return None;
    }
    let response = RESOLVERS.into_iter()
        .find_map(|url| request::<DnsResponse>(url, "application/dns-json")
            .filter(|response| response.status == 0 && !response.truncated))?;
    response.mirror(&country).map(|domain| format!("https://{domain}"))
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

#[derive(Deserialize)]
struct Address {
    location: Location,
}

#[derive(Deserialize)]
struct Location {
    country_code: String,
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
