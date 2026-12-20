//! IPv4 options for a saved Wi-Fi network. Only these fields leave the device
//! worker. Authentication material stays in iwd's own profile.
use std::net::Ipv4Addr;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IpField {
    Address,
    Netmask,
    Gateway,
    Primary,
    Secondary,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StaticIp {
    pub address: Ipv4Addr,
    pub netmask: Ipv4Addr,
    pub gateway: Ipv4Addr,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WifiIp {
    /// None selects DHCP. DNS can be overridden independently.
    pub manual: Option<StaticIp>,
    pub dns: Vec<Ipv4Addr>,
}

impl WifiIp {
    pub fn validate(&self) -> Result<(), IpField> {
        fn unicast(ip: Ipv4Addr) -> bool {
            matches!(ip.octets()[0], 1..=223) && !ip.is_loopback()
        }
        if let Some(StaticIp { address, netmask, gateway }) = self.manual {
            let mask = u32::from(netmask);
            let bits = mask.leading_ones();
            if !(1..=31).contains(&bits) || mask.count_ones() != bits {
                return Err(IpField::Netmask);
            }
            let host = |ip| {
                let suffix = u32::from(ip) & !mask;
                unicast(ip) && (bits == 31 || (suffix != 0 && suffix != !mask))
            };
            if !host(address) {
                return Err(IpField::Address);
            }
            if !host(gateway) || address == gateway || (u32::from(address) ^ u32::from(gateway)) & mask != 0 {
                return Err(IpField::Gateway);
            }
        }
        for (i, &ip) in self.dns.iter().enumerate() {
            if !unicast(ip) {
                return Err(if i == 0 { IpField::Primary } else { IpField::Secondary });
            }
        }
        Ok(())
    }
}

#[cfg(any(target_os = "linux", all(test, unix)))]
pub(super) mod profiles {
    use super::*;
    use std::fs;
    use std::io::{self, Read};
    use std::os::unix::fs::OpenOptionsExt;
    use std::path::{Path, PathBuf};

    /// A literal iwd profile name or an SSID encoded as `=HEX`.
    pub fn known_name(file: &str) -> Option<String> {
        let (stem, kind) = file.rsplit_once('.')?;
        if !matches!(kind, "psk" | "open" | "8021x") || stem.is_empty() {
            return None;
        }
        let Some(hex) = stem.strip_prefix('=') else { return Some(stem.to_string()) };
        let bytes: Option<Vec<u8>> =
            (0..hex.len()).step_by(2).map(|i| hex.get(i..i + 2).and_then(|b| u8::from_str_radix(b, 16).ok())).collect();
        bytes.and_then(|b| String::from_utf8(b).ok())
    }

    // Never build a path from an SSID. The connection API only identifies a
    // network by name, so don't guess if multiple security types share it.
    fn profile(dir: &Path, ssid: &str) -> io::Result<(PathBuf, String)> {
        let mut path = None;
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            if entry.file_name().to_str().and_then(known_name).as_deref() == Some(ssid) {
                if path.is_some() || !entry.file_type()?.is_file() {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                path = Some(entry.path());
            }
        }
        let path = path.ok_or(io::ErrorKind::NotFound)?;
        let mut raw = String::new();
        fs::File::options().read(true).custom_flags(libc::O_NOFOLLOW).open(&path)?.read_to_string(&mut raw)?;
        Ok((path, raw))
    }

    pub fn load(dir: &Path, ssid: &str) -> Option<WifiIp> {
        parse(&profile(dir, ssid).ok()?.1)
    }

    pub fn save(dir: &Path, ssid: &str, ip: &WifiIp) -> io::Result<()> {
        ip.validate().map_err(|_| io::ErrorKind::InvalidInput)?;
        let (path, raw) = profile(dir, ssid)?;
        let old = parse(&raw).ok_or(io::ErrorKind::InvalidData)?;
        if old == *ip {
            return Ok(());
        }
        let updated = patch(&raw, ip, old.manual != ip.manual);
        gizlet_launcher::permissions::write_private(&path, updated.as_bytes())
    }

    fn parse(raw: &str) -> Option<WifiIp> {
        let mut ipv4 = false;
        let mut seen = false;
        let mut address = None;
        let mut netmask = Ipv4Addr::new(255, 255, 255, 0);
        let mut gateway = None;
        let mut dns = Vec::new();
        for line in raw.lines().map(str::trim) {
            if line.starts_with('[') {
                ipv4 = line == "[IPv4]";
                if ipv4 && seen {
                    return None;
                }
                seen |= ipv4;
            } else if ipv4 {
                let Some((key, value)) = line.split_once('=') else { continue };
                let value = value.trim();
                match key.trim() {
                    "Address" => address = Some(value.parse().ok()?),
                    "Netmask" => netmask = value.parse().ok()?,
                    "Gateway" => gateway = Some(value.parse().ok()?),
                    "DNS" => dns = value.split_ascii_whitespace().map(str::parse).collect::<Result<_, _>>().ok()?,
                    _ => {}
                }
            }
        }
        let manual = match address {
            Some(address) => Some(StaticIp { address, netmask, gateway: gateway? }),
            None => None,
        };
        Some(WifiIp { manual, dns })
    }

    /// Keep the original text of every unrelated setting and group. Drop
    /// an explicit broadcast bound to the old subnet when addresses change.
    fn patch(raw: &str, ip: &WifiIp, changed_subnet: bool) -> String {
        let mut fields = String::new();
        if let Some(StaticIp { address, netmask, gateway }) = ip.manual {
            fields.push_str(&format!("Address={address}\nNetmask={netmask}\nGateway={gateway}\n"));
        }
        if !ip.dns.is_empty() {
            let dns = ip.dns.iter().map(ToString::to_string).collect::<Vec<_>>().join(" ");
            fields.push_str(&format!("DNS={dns}\n"));
        }
        let mut result = String::new();
        let mut ipv4 = false;
        let mut seen = false;
        for line in raw.split_inclusive('\n') {
            let text = line.trim();
            if text.starts_with('[') {
                ipv4 = text == "[IPv4]";
                if ipv4 {
                    seen = true;
                    result.push_str("[IPv4]\n");
                    result.push_str(&fields);
                    continue;
                }
            }
            if ipv4 {
                if let Some((key, _)) = text.split_once('=') {
                    match key.trim() {
                        "Address" | "Netmask" | "Gateway" | "DNS" => continue,
                        "Broadcast" if changed_subnet => continue,
                        _ => {}
                    }
                }
            }
            result.push_str(line);
        }
        if !seen && !fields.is_empty() {
            if !result.ends_with('\n') {
                result.push('\n');
            }
            result.push_str("\n[IPv4]\n");
            result.push_str(&fields);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> WifiIp {
        WifiIp {
            manual: Some(StaticIp {
                address: [192, 168, 1, 20].into(),
                netmask: [255, 255, 255, 0].into(),
                gateway: [192, 168, 1, 1].into(),
            }),
            dns: vec![[192, 168, 1, 1].into(), [1, 1, 1, 1].into()],
        }
    }

    #[test]
    fn validates_hosts_mask_and_dns_before_saving() {
        let mut ip = sample();
        let manual = ip.manual.unwrap();
        for mask in [[255, 0, 255, 0], [0; 4], [255; 4]] {
            ip.manual = Some(StaticIp { netmask: mask.into(), ..manual });
            assert_eq!(ip.validate(), Err(IpField::Netmask));
        }
        for addr in [[0; 4], [192, 168, 1, 0], [192, 168, 1, 255], [224, 0, 0, 1]] {
            ip.manual = Some(StaticIp { address: addr.into(), ..manual });
            assert_eq!(ip.validate(), Err(IpField::Address));
        }
        for gw in [manual.address, [192, 168, 2, 1].into(), [192, 168, 1, 255].into()] {
            ip.manual = Some(StaticIp { gateway: gw, ..manual });
            assert_eq!(ip.validate(), Err(IpField::Gateway));
        }
        ip.manual = None;
        assert_eq!(ip.validate(), Ok(()));
        ip.dns[1] = Ipv4Addr::UNSPECIFIED;
        assert_eq!(ip.validate(), Err(IpField::Secondary));
    }

    #[test]
    #[cfg(unix)]
    fn saved_iwd_profile_round_trips_static_dns_override_and_dhcp_privately() {
        use std::fs;
        use std::os::unix::fs::{symlink, PermissionsExt};
        let dir = std::env::temp_dir().join(format!("gizlet-wifi-ip-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let ssid = "小米";
        let path = dir.join("=e5b08fe7b1b3.psk");
        let other = dir.join("Cafe.open");
        let original = "[Security]\n# test\n[Settings]\nAutoConnect=false";
        fs::write(&path, original).unwrap();
        fs::write(&other, "[Settings]\nHidden=true\n").unwrap();
        assert_eq!(profiles::load(&dir, ssid), Some(WifiIp::default()));
        let mut ip = sample();
        profiles::save(&dir, ssid, &ip).unwrap();
        assert_eq!(profiles::load(&dir, ssid), Some(ip.clone()));
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.starts_with(original));
        assert!(text.contains(
            "[IPv4]\nAddress=192.168.1.20\nNetmask=255.255.255.0\nGateway=192.168.1.1\nDNS=192.168.1.1 1.1.1.1\n"
        ));
        let extra = "SendHostname=true\n[IPv6]\nAddress=fd00::1/64\nDNS=fd00::2\n";
        fs::write(&path, format!("{text}Broadcast=192.168.1.255\n{extra}")).unwrap();
        ip.manual = None;
        profiles::save(&dir, ssid, &ip).unwrap();
        assert_eq!(profiles::load(&dir, ssid), Some(ip));
        profiles::save(&dir, ssid, &WifiIp::default()).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), format!("{original}\n\n[IPv4]\n{extra}"));
        assert_eq!(fs::read_to_string(&other).unwrap(), "[Settings]\nHidden=true\n");
        assert!(profiles::save(&dir, "../Cafe", &sample()).is_err());
        symlink(&path, dir.join("link.open")).unwrap();
        assert!(profiles::save(&dir, "link", &sample()).is_err());
        fs::write(dir.join("Cafe.psk"), "").unwrap();
        assert!(profiles::save(&dir, "Cafe", &sample()).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn edits_to_another_saved_network_do_not_disconnect_current_wifi() {
        use super::super::{fake, IpOutcome};
        let mut wifi = fake::devices().wifi.unwrap();
        wifi.connect("Coffee House", None).unwrap();
        assert_eq!(wifi.apply_ip("Gizlet Lab", &sample(), true), IpOutcome::Saved);
        assert_eq!(wifi.state().unwrap().link.ssid.as_deref(), Some("Coffee House"));
        assert_eq!(wifi.read_ip("Gizlet Lab"), Some(sample()));
        assert_eq!(wifi.read_ip("Coffee House"), Some(WifiIp::default()));
        wifi.forget("Gizlet Lab").unwrap();
        assert_eq!(wifi.apply_ip("Gizlet Lab", &sample(), true), IpOutcome::SaveFailed);
        assert_eq!(wifi.read_ip("Gizlet Lab"), None);
    }
}
