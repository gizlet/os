//! Connected USB peripherals read from Linux sysfs (`/sys/bus/usb/devices`).
//!
//! Skips internal root hubs (`usb1`, `usb2`, …) and interface directories
//! (`1-1:1.0`), collecting each attached device's USB ID, negotiated speed,
//! bound kernel drivers and exposed network, Bluetooth, serial or printer
//! interfaces so handheld users can verify OTG hardware at a glance.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

/// One USB device attached to a bus port, with its bound drivers and interfaces.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsbDevice {
    /// Sysfs port path such as `1-1` or `1-1.2`.
    pub bus_path: String,
    /// Lowercase 4-hex USB vendor ID (for example `303a`).
    pub vendor_id: String,
    /// Lowercase 4-hex USB product ID (for example `4002`).
    pub product_id: String,
    pub manufacturer: Option<String>,
    pub product: Option<String>,
    /// Raw speed string from sysfs in Mbps (for example `480`, `12`, `1.5`).
    pub speed_mbps: Option<String>,
    /// Kernel drivers bound to any of this device's interfaces (sorted, unique).
    pub drivers: Vec<String>,
    /// Exposed kernel interfaces such as `wlan0`, `hci0`, `ttyUSB0`, `lp0`.
    pub interfaces: Vec<String>,
    /// Canonicalized sysfs path (e.g. `/sys/devices/platform/soc/5200000.usb/usb2/2-1`)
    /// used to match a peripheral to its physical USB port's `controllers`.
    pub sysfs_path: Option<String>,
}

impl UsbDevice {
    /// Canonical `vid:pid` string (for example `303a:4002`).
    pub fn id(&self) -> String {
        format!("{}:{}", self.vendor_id, self.product_id)
    }

    /// Best human-readable name for the device.
    pub fn display_name(&self) -> String {
        if let Some(name) = self.product.as_deref().filter(|s| !s.is_empty()) {
            return name.to_string();
        }
        if let Some(vendor) = self.manufacturer.as_deref().filter(|s| !s.is_empty()) {
            return vendor.to_string();
        }
        format!("USB {}", self.id())
    }

    /// Compact speed label (`480M`, `12M`, `1.5M`, `5G`, …).
    pub fn speed_label(&self) -> Option<String> {
        let raw = self.speed_mbps.as_deref()?.trim();
        if raw.is_empty() {
            return None;
        }
        if let Ok(mbps) = raw.parse::<u32>() {
            if mbps >= 1000 && mbps % 1000 == 0 {
                return Some(format!("{}G", mbps / 1000));
            }
            return Some(format!("{mbps}M"));
        }
        Some(format!("{raw}M"))
    }

    /// Compact ID, USB bus speed and bus port summary (`303a:4002 · USB 480M · 1-1`).
    pub fn id_summary(&self) -> String {
        match self.speed_label() {
            Some(speed) => format!("{} · USB {speed} · {}", self.id(), self.bus_path),
            None => format!("{} · {}", self.id(), self.bus_path),
        }
    }
}

/// Lists connected USB peripherals on this machine.
pub fn devices() -> Vec<UsbDevice> {
    #[cfg(target_os = "linux")]
    {
        read_from(Path::new("/sys/bus/usb/devices"))
    }
    #[cfg(not(target_os = "linux"))]
    {
        Vec::new()
    }
}

/// Reads USB devices from a sysfs-shaped directory tree.
pub fn read_from(root: &Path) -> Vec<UsbDevice> {
    let Ok(entries) = fs::read_dir(root) else { return Vec::new() };
    let mut paths: Vec<(String, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            Some((name, entry.path()))
        })
        .collect();
    paths.sort_by(|a, b| a.0.cmp(&b.0));

    let mut devices = Vec::new();
    for (name, dev_dir) in &paths {
        if name.starts_with("usb") || name.contains(':') {
            continue;
        }
        let Some(vendor_id) = read_trim(&dev_dir.join("idVendor")).map(|s| s.to_ascii_lowercase()) else {
            continue;
        };
        let Some(product_id) = read_trim(&dev_dir.join("idProduct")).map(|s| s.to_ascii_lowercase()) else {
            continue;
        };
        let manufacturer = read_descriptor_string(&dev_dir.join("manufacturer"));
        let product = read_descriptor_string(&dev_dir.join("product"));
        let speed_mbps = read_trim(&dev_dir.join("speed")).filter(|s| !s.is_empty());

        let mut drivers = BTreeSet::new();
        let mut interfaces = BTreeSet::new();
        collect_exposed(dev_dir, &mut interfaces);

        let prefix = format!("{name}:");
        let mut iface_dirs: Vec<PathBuf> = paths
            .iter()
            .filter(|(other, _)| other.starts_with(&prefix))
            .map(|(_, p)| p.clone())
            .collect();
        if let Ok(children) = fs::read_dir(dev_dir) {
            for child in children.flatten() {
                if child.file_name().to_string_lossy().starts_with(&prefix) {
                    let path = child.path();
                    if !iface_dirs.iter().any(|existing| existing.file_name() == path.file_name()) {
                        iface_dirs.push(path);
                    }
                }
            }
        }

        for iface in iface_dirs {
            if let Some(driver) = driver_name(&iface) {
                drivers.insert(driver);
            }
            collect_exposed(&iface, &mut interfaces);
        }

        devices.push(UsbDevice {
            bus_path: name.clone(),
            vendor_id,
            product_id,
            manufacturer,
            product,
            speed_mbps,
            drivers: drivers.into_iter().collect(),
            interfaces: interfaces.into_iter().collect(),
            sysfs_path: fs::canonicalize(dev_dir).ok().map(|p| p.to_string_lossy().into_owned()),
        });
    }

    devices.sort_by(|a, b| bus_sort_key(&a.bus_path).cmp(&bus_sort_key(&b.bus_path)).then_with(|| a.bus_path.cmp(&b.bus_path)));
    devices
}

fn read_trim(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

/// Reads a USB string descriptor file from sysfs (such as `product` or
/// `manufacturer`) and strips unprogrammed EEPROM/eFuse padding and control
/// characters.
///
/// Cheap USB peripherals (for example Realtek RTL8188EU `0bda:0179`) often
/// leave unused tail bytes of fixed-length string slots at `0xFF`, which the
/// Linux USB core decodes from UTF-16LE `0x00FF` into UTF-8 `ÿ` (`U+00FF`).
pub fn read_descriptor_string(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    let before_nul = bytes.split(|&b| b == 0).next().unwrap_or(&bytes);
    sanitize_descriptor_string(&String::from_utf8_lossy(before_nul))
}

/// Cleans a decoded USB string descriptor, returning `None` if nothing
/// human-readable remains.
pub fn sanitize_descriptor_string(raw: &str) -> Option<String> {
    let before_nul = raw.split('\0').next().unwrap_or(raw);
    let mut cleaned = String::with_capacity(before_nul.len());
    for c in before_nul.chars() {
        if matches!(c, '\u{fffd}' | '\u{fffe}' | '\u{ffff}') {
            continue;
        }
        if c.is_control() {
            if c.is_whitespace() && !cleaned.ends_with(' ') {
                cleaned.push(' ');
            }
            continue;
        }
        cleaned.push(c);
    }
    let trimmed = cleaned.trim_matches(|c: char| c.is_whitespace() || c == '\u{00ff}');
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn driver_name(dir: &Path) -> Option<String> {
    let target = fs::read_link(dir.join("driver")).ok()?;
    target.file_name()?.to_str().filter(|s| !s.is_empty()).map(str::to_string)
}

fn collect_exposed(dir: &Path, out: &mut BTreeSet<String>) {
    for sub in ["net", "tty", "usbmisc"] {
        if let Ok(entries) = fs::read_dir(dir.join(sub)) {
            for entry in entries.flatten() {
                if let Ok(name) = entry.file_name().into_string() {
                    if !name.is_empty() {
                        out.insert(name);
                    }
                }
            }
        }
    }
    if let Ok(entries) = fs::read_dir(dir.join("bluetooth")) {
        for entry in entries.flatten() {
            if let Ok(name) = entry.file_name().into_string() {
                if name.starts_with("hci") {
                    out.insert(name);
                }
            }
        }
    }
    if let Ok(entries) = fs::read_dir(dir.join("sound")) {
        for entry in entries.flatten() {
            if let Ok(name) = entry.file_name().into_string() {
                if name.starts_with("card") {
                    out.insert(name);
                }
            }
        }
    }
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            if let Ok(name) = entry.file_name().into_string() {
                if name.starts_with("ttyUSB") || name.starts_with("ttyACM") {
                    out.insert(name);
                }
            }
        }
    }
}

fn bus_sort_key(path: &str) -> Vec<u32> {
    path.split(['-', '.']).map(|part| part.parse::<u32>().unwrap_or(u32::MAX)).collect()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn temp_sysfs(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("gizlet-usb-test-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn reads_usb_devices_drivers_and_interfaces() {
        let root = temp_sysfs("devices");

        // Root hub must be ignored.
        let hub = root.join("usb1");
        fs::create_dir_all(&hub).unwrap();
        fs::write(hub.join("idVendor"), "1d6b\n").unwrap();
        fs::write(hub.join("idProduct"), "0002\n").unwrap();
        fs::write(hub.join("product"), "DWC OTG Controller\n").unwrap();

        // ESP32-S31 ESP-Hosted USB Wi-Fi + dual-mode Bluetooth adapter.
        let s31 = root.join("1-1");
        fs::create_dir_all(s31.join("bluetooth/hci0")).unwrap();
        fs::write(s31.join("idVendor"), "303A\n").unwrap();
        fs::write(s31.join("idProduct"), "4002\n").unwrap();
        fs::write(s31.join("manufacturer"), "Espressif\n").unwrap();
        fs::write(s31.join("product"), "ESP-Hosted Wi-Fi Transport\n").unwrap();
        fs::write(s31.join("speed"), "480\n").unwrap();
        let s31_if = root.join("1-1:1.0");
        fs::create_dir_all(s31_if.join("net/wlan0")).unwrap();
        symlink("../../bus/usb/drivers/esp_usb", s31_if.join("driver")).unwrap();

        // Serial adapter with unbound interface and direct ttyUSB0 child.
        let uart = root.join("1-10");
        fs::create_dir_all(&uart).unwrap();
        fs::write(uart.join("idVendor"), "10c4\n").unwrap();
        fs::write(uart.join("idProduct"), "ea60\n").unwrap();
        fs::write(uart.join("speed"), "12\n").unwrap();
        let uart_if = uart.join("1-10:1.0");
        fs::create_dir_all(uart_if.join("ttyUSB0")).unwrap();
        symlink("../../bus/usb/drivers/cp210x", uart_if.join("driver")).unwrap();

        // Unbound peripheral (no driver, no product string).
        let raw = root.join("1-2");
        fs::create_dir_all(&raw).unwrap();
        fs::write(raw.join("idVendor"), "1234\n").unwrap();
        fs::write(raw.join("idProduct"), "5678\n").unwrap();
        fs::write(raw.join("speed"), "5000\n").unwrap();

        // USB Audio headset exposing ALSA sound card interface.
        let audio = root.join("1-3");
        fs::create_dir_all(&audio).unwrap();
        fs::write(audio.join("idVendor"), "3302\n").unwrap();
        fs::write(audio.join("idProduct"), "29e3\n").unwrap();
        fs::write(audio.join("product"), "USB Audio\n").unwrap();
        fs::write(audio.join("speed"), "12\n").unwrap();
        let audio_if = root.join("1-3:1.0");
        fs::create_dir_all(audio_if.join("sound/card1")).unwrap();
        symlink("../../bus/usb/drivers/snd-usb-audio", audio_if.join("driver")).unwrap();

        let list = read_from(&root);
        let _ = fs::remove_dir_all(&root);

        assert_eq!(list.len(), 4);
        assert_eq!(list[0].bus_path, "1-1");
        assert_eq!(list[0].id(), "303a:4002");
        assert_eq!(list[0].display_name(), "ESP-Hosted Wi-Fi Transport");
        assert_eq!(list[0].id_summary(), "303a:4002 · USB 480M · 1-1");
        assert_eq!(list[0].drivers, vec!["esp_usb"]);
        assert_eq!(list[0].interfaces, vec!["hci0", "wlan0"]);

        // Natural port sorting: 1-2 and 1-3 come before 1-10.
        assert_eq!(list[1].bus_path, "1-2");
        assert_eq!(list[1].display_name(), "USB 1234:5678");
        assert_eq!(list[1].id_summary(), "1234:5678 · USB 5G · 1-2");
        assert!(list[1].drivers.is_empty());
        assert!(list[1].interfaces.is_empty());

        assert_eq!(list[2].bus_path, "1-3");
        assert_eq!(list[2].id(), "3302:29e3");
        assert_eq!(list[2].drivers, vec!["snd-usb-audio"]);
        assert_eq!(list[2].interfaces, vec!["card1"]);

        assert_eq!(list[3].bus_path, "1-10");
        assert_eq!(list[3].id_summary(), "10c4:ea60 · USB 12M · 1-10");
        assert_eq!(list[3].drivers, vec!["cp210x"]);
        assert_eq!(list[3].interfaces, vec!["ttyUSB0"]);
    }

    #[test]
    fn sanitizes_usb_descriptor_padding_and_garbage() {
        let root = temp_sysfs("sanitize");

        // Realtek RTL8188EU/ETV with 4 unprogrammed 0xFF eFuse bytes decoded by Linux as U+00FF (ÿ).
        let rtl = root.join("3-1");
        fs::create_dir_all(&rtl).unwrap();
        fs::write(rtl.join("idVendor"), "0bda\n").unwrap();
        fs::write(rtl.join("idProduct"), "0179\n").unwrap();
        fs::write(rtl.join("manufacturer"), "Realtek\u{00ff}\u{00ff}\n").unwrap();
        fs::write(rtl.join("product"), "802.11n\u{00ff}\u{00ff}\u{00ff}\u{00ff}\n").unwrap();

        // Raw invalid UTF-8 0xFF tail bytes and NUL-terminated buffer with trailing garbage.
        let raw_bytes = root.join("3-2");
        fs::create_dir_all(&raw_bytes).unwrap();
        fs::write(raw_bytes.join("idVendor"), "1111\n").unwrap();
        fs::write(raw_bytes.join("idProduct"), "2222\n").unwrap();
        fs::write(raw_bytes.join("manufacturer"), b"Vendor\x00garbage\xff\n").unwrap();
        fs::write(raw_bytes.join("product"), b"Dongle\xff\xff\xff\n").unwrap();

        // Completely unprogrammed product string falls back to cleaned manufacturer.
        let blank_prod = root.join("3-3");
        fs::create_dir_all(&blank_prod).unwrap();
        fs::write(blank_prod.join("idVendor"), "3333\n").unwrap();
        fs::write(blank_prod.join("idProduct"), "4444\n").unwrap();
        fs::write(blank_prod.join("manufacturer"), "Acme\x01\r\nCorp\u{ffff}\u{fffe}\n").unwrap();
        fs::write(blank_prod.join("product"), "\u{00ff}\u{00ff}\u{00ff}\u{00ff}\n").unwrap();

        // Both product and manufacturer are only padding -> falls back to USB vid:pid.
        let all_pad = root.join("3-4");
        fs::create_dir_all(&all_pad).unwrap();
        fs::write(all_pad.join("idVendor"), "5555\n").unwrap();
        fs::write(all_pad.join("idProduct"), "6666\n").unwrap();
        fs::write(all_pad.join("manufacturer"), b"\xff\xff\xff\n").unwrap();
        fs::write(all_pad.join("product"), "\0ignored\n").unwrap();

        let list = read_from(&root);
        let _ = fs::remove_dir_all(&root);

        assert_eq!(list.len(), 4);
        assert_eq!(list[0].manufacturer.as_deref(), Some("Realtek"));
        assert_eq!(list[0].product.as_deref(), Some("802.11n"));
        assert_eq!(list[0].display_name(), "802.11n");

        assert_eq!(list[1].manufacturer.as_deref(), Some("Vendor"));
        assert_eq!(list[1].product.as_deref(), Some("Dongle"));
        assert_eq!(list[1].display_name(), "Dongle");

        assert_eq!(list[2].manufacturer.as_deref(), Some("Acme Corp"));
        assert_eq!(list[2].product, None);
        assert_eq!(list[2].display_name(), "Acme Corp");

        assert_eq!(list[3].manufacturer, None);
        assert_eq!(list[3].product, None);
        assert_eq!(list[3].display_name(), "USB 5555:6666");

        assert_eq!(sanitize_descriptor_string("  802.11n \u{00ff}\u{00ff} \n"), Some("802.11n".into()));
        assert_eq!(sanitize_descriptor_string("ESP-Hosted Wi-Fi Transport"), Some("ESP-Hosted Wi-Fi Transport".into()));
        assert_eq!(sanitize_descriptor_string("无线网卡\u{00ff}\u{00ff}"), Some("无线网卡".into()));
        assert_eq!(sanitize_descriptor_string("   \t\r\n  "), None);
    }
}
