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
    /// A local-only network need not supply a default route.
    pub gateway: Option<Ipv4Addr>,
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
            // ELL's IPv4 netconfig rejects /31 and /32 even for point-to-point links.
            if !(1..=30).contains(&bits) || mask.count_ones() != bits {
                return Err(IpField::Netmask);
            }
            let host = |ip| {
                let suffix = u32::from(ip) & !mask;
                unicast(ip) && suffix != 0 && suffix != !mask
            };
            if !host(address) {
                return Err(IpField::Address);
            }
            if gateway.is_some_and(|gw| !host(gw) || address == gw || (u32::from(address) ^ u32::from(gw)) & mask != 0)
            {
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
    use std::io;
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
    fn profile(dir: &Path, ssid: &str) -> io::Result<(PathBuf, fs::File)> {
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
        let file = fs::File::options().read(true).custom_flags(libc::O_NOFOLLOW).open(&path)?;
        Ok((path, file))
    }

    pub fn load(dir: &Path, ssid: &str) -> Option<WifiIp> {
        let (_, file) = profile(dir, ssid).ok()?;
        parse(&io::read_to_string(file).ok()?)
    }

    pub struct Join {
        pub security: &'static str,
        pub ip: WifiIp,
        pub needs_auto: bool,
        pub auto_enabled: bool,
    }

    impl Join {
        pub fn address_ready(&self, iface: &str, links: &[super::super::Link]) -> bool {
            links.iter().filter(|link| link.name == iface).flat_map(|link| &link.addresses).any(|addr| {
                let std::net::IpAddr::V4(v4) = addr else { return false };
                self.ip.manual.map_or(!v4.is_link_local(), |m| *v4 == m.address)
            })
        }
    }

    /// iwd 3.8 only loads saved settings for open networks on autoconnect.
    /// Other security types call network_settings_load during Connect too.
    pub fn join(dir: &Path, ssid: &str) -> Option<Join> {
        let (path, file) = profile(dir, ssid).ok()?;
        let security = match path.extension()?.to_str()? {
            "open" => "open",
            "psk" => "psk",
            "8021x" => "8021x",
            _ => return None,
        };
        let raw = io::read_to_string(file).ok()?;
        let ip = parse(&raw)?;
        let mut group = "";
        let mut auto_enabled = true;
        let mut gateway = false;
        for line in raw.lines().map(str::trim) {
            if line.starts_with('[') {
                group = line;
            } else if let Some((key, value)) = line.split_once('=') {
                match (group, key.trim()) {
                    ("[Settings]", "AutoConnect") => auto_enabled = value.trim().eq_ignore_ascii_case("true"),
                    ("[IPv4]", "Gateway") => gateway = true,
                    _ => {}
                }
            }
        }
        let needs_auto = security == "open" && (gateway || ip.manual.is_some() || !ip.dns.is_empty());
        Some(Join { security, ip, needs_auto, auto_enabled })
    }

    pub fn save(dir: &Path, ssid: &str, ip: &WifiIp) -> io::Result<()> {
        ip.validate().map_err(|_| io::ErrorKind::InvalidInput)?;
        let (path, file) = profile(dir, ssid)?;
        // iwd ranks automatic connections by the profile's mtime. Editing a
        // saved network must not make it the most recently connected one.
        let connected_at = file.metadata()?.modified()?;
        let raw = io::read_to_string(file)?;
        let old = parse(&raw).ok_or(io::ErrorKind::InvalidData)?;
        if old == *ip {
            return Ok(());
        }
        let updated = patch(&raw, &old, ip);
        gizlet_launcher::permissions::write_private_with_mtime(&path, updated.as_bytes(), Some(connected_at))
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
        let manual = address.map(|address| StaticIp { address, netmask, gateway });
        Some(WifiIp { manual, dns })
    }

    /// iwd permits independent gateway and DNS overrides with DHCP. Leave
    /// addressing untouched on DNS-only edits, including an existing gateway.
    fn patch(raw: &str, old: &WifiIp, ip: &WifiIp) -> String {
        let address_changed = old.manual != ip.manual;
        let dns_changed = old.dns != ip.dns;
        let subnet = |m: StaticIp| (u32::from(m.address) & u32::from(m.netmask), m.netmask);
        let subnet_changed = old.manual.map(subnet) != ip.manual.map(subnet);
        let mut fields = String::new();
        if address_changed {
            if let Some(StaticIp { address, netmask, gateway }) = ip.manual {
                fields.push_str(&format!("Address={address}\nNetmask={netmask}\n"));
                if let Some(gw) = gateway {
                    fields.push_str(&format!("Gateway={gw}\n"));
                }
            }
        }
        if dns_changed && !ip.dns.is_empty() {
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
                        "Address" | "Netmask" | "Gateway" if address_changed => continue,
                        "Broadcast" if subnet_changed => continue,
                        "DNS" if dns_changed => continue,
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
                gateway: Some([192, 168, 1, 1].into()),
            }),
            dns: vec![[192, 168, 1, 1].into(), [1, 1, 1, 1].into()],
        }
    }

    #[test]
    fn validates_hosts_mask_and_dns_before_saving() {
        let mut ip = sample();
        let manual = ip.manual.unwrap();
        for mask in [[255, 0, 255, 0], [0; 4], [255, 255, 255, 254], [255; 4]] {
            ip.manual = Some(StaticIp { netmask: mask.into(), ..manual });
            assert_eq!(ip.validate(), Err(IpField::Netmask));
        }
        for addr in [[0; 4], [192, 168, 1, 0], [192, 168, 1, 255], [224, 0, 0, 1]] {
            ip.manual = Some(StaticIp { address: addr.into(), ..manual });
            assert_eq!(ip.validate(), Err(IpField::Address));
        }
        for gw in [manual.address, [192, 168, 2, 1].into(), [192, 168, 1, 255].into()] {
            ip.manual = Some(StaticIp { gateway: Some(gw), ..manual });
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
        let then = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        fs::File::options().write(true).open(&path).unwrap().set_modified(then).unwrap();
        fs::write(&other, "[Settings]\nHidden=true\n").unwrap();
        assert_eq!(profiles::load(&dir, ssid), Some(WifiIp::default()));
        let mut ip = sample();
        profiles::save(&dir, ssid, &ip).unwrap();
        assert_eq!(profiles::load(&dir, ssid), Some(ip.clone()));
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), then);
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

    #[cfg(unix)]
    #[test]
    fn dns_edits_leave_a_dhcp_gateway_override_intact() {
        use std::fs;
        let dir = std::env::temp_dir().join(format!("gizlet-wifi-dns-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("Office.open");
        let original = "[IPv4]\nGateway=192.168.1.254\nSendHostname=true\n";
        fs::write(&path, original).unwrap();
        let ip = WifiIp { manual: None, dns: vec![[9, 9, 9, 9].into()] };
        profiles::save(&dir, "Office", &ip).unwrap();
        assert_eq!(profiles::load(&dir, "Office"), Some(ip));
        assert!(fs::read_to_string(&path).unwrap().contains("Gateway=192.168.1.254\n"));
        profiles::save(&dir, "Office", &WifiIp::default()).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        // A static local network without a router is valid too. It must
        // remain editable and the user can switch it back to DHCP.
        fs::write(&path, "[IPv4]\nAddress=10.7.0.2\n").unwrap();
        let mut isolated = profiles::load(&dir, "Office").unwrap();
        assert_eq!(isolated.manual.unwrap().gateway, None);
        isolated.manual.as_mut().unwrap().address = [10, 7, 0, 4].into();
        profiles::save(&dir, "Office", &isolated).unwrap();
        assert_eq!(profiles::load(&dir, "Office"), Some(isolated));
        profiles::save(&dir, "Office", &WifiIp::default()).unwrap();
        assert_eq!(profiles::load(&dir, "Office"), Some(WifiIp::default()));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn wait_for_the_requested_ipv4_on_the_selected_adapter() {
        use super::super::{Link, LinkKind};
        let mut join = profiles::Join { security: "psk", ip: sample(), needs_auto: false, auto_enabled: true };
        let mut wlan = Link {
            name: "wlan0".into(),
            kind: LinkKind::Wifi,
            addresses: vec!["fd01::1".parse().unwrap(), [169, 254, 33, 9].into()],
            connection: 1,
        };
        assert!(!join.address_ready("wlan0", std::slice::from_ref(&wlan)));
        wlan.addresses.push([192, 168, 1, 20].into());
        assert!(!join.address_ready("wlan1", std::slice::from_ref(&wlan)));
        assert!(join.address_ready("wlan0", std::slice::from_ref(&wlan)));
        wlan.addresses[2] = [192, 168, 1, 21].into();
        assert!(!join.address_ready("wlan0", std::slice::from_ref(&wlan)));
        join.ip.manual = None;
        assert!(join.address_ready("wlan0", &[wlan]));
    }

    #[test]
    #[cfg(unix)]
    fn only_configured_open_networks_need_automatic_association() {
        use std::fs;
        let dir = std::env::temp_dir().join(format!("gizlet-join-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("Public.open");
        fs::write(&path, "[Settings]\nAutoConnect=true\n").unwrap();
        assert!(!profiles::join(&dir, "Public").unwrap().needs_auto);
        profiles::save(&dir, "Public", &sample()).unwrap();
        let open = profiles::join(&dir, "Public").unwrap();
        assert!(open.needs_auto && open.auto_enabled);
        assert_eq!(open.ip, sample());
        fs::write(&path, "[Settings]\nAutoConnect=false\n[IPv4]\nDNS=9.9.9.9\n").unwrap();
        let manual = profiles::join(&dir, "Public").unwrap();
        assert!(manual.needs_auto && !manual.auto_enabled);
        fs::rename(path, dir.join("Public.psk")).unwrap();
        let secure = profiles::join(&dir, "Public").unwrap();
        assert!(!secure.needs_auto);
        assert_eq!(secure.security, "psk");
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
