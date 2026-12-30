//! What the device's account knows of Wi-Fi Access, whose service is `gizlet remote serve`: the
//! handheld's LAN key, the switches, and the report that tells gizlet.io where computers of the
//! account reach the handheld.
//!
//! The **LAN key** is an ECDSA P-256 key with a self-signed certificate, made when the handheld
//! signs in and deleted when it signs out (`<prefix>/device/store/lan-key`, owner only). It tells
//! gizlet.io the SHA-256 of the key's SubjectPublicKeyInfo ([`Identity::key`]), and computers
//! accept the handheld's HTTPS only with that key.

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

fn store_dir(prefix: &Path) -> PathBuf {
    prefix.join("device/store")
}

/// A name a handheld reports: letters, digits and `-`, 1 to 63 of them.
pub fn valid_host(host: &str) -> bool {
    (1..=63).contains(&host.len()) && host.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// The handheld's LAN key and its self-signed certificate.
#[derive(Clone)]
pub struct Identity {
    pkcs8: Vec<u8>,
    cert: Vec<u8>,
    spki: Vec<u8>,
}

#[derive(Serialize, Deserialize)]
struct Saved {
    pkcs8: String,
    cert: String,
}

impl Identity {
    pub fn path(prefix: &Path) -> PathBuf {
        store_dir(prefix).join("lan-key")
    }

    /// A new key, with a certificate naming `host` (`CN=host`, `DNS:host.local`).
    pub fn generate(host: &str) -> Result<Identity, String> {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).map_err(|_| "cannot make a LAN key".to_string())?;
        Identity::from_parts(pkcs8.as_ref().to_vec(), None, host)
    }

    fn from_parts(pkcs8: Vec<u8>, cert: Option<Vec<u8>>, host: &str) -> Result<Identity, String> {
        let rng = SystemRandom::new();
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &pkcs8, &rng).map_err(|_| "the LAN key cannot be read".to_string())?;
        let spki = spki(pair.public_key().as_ref());
        let cert = match cert {
            Some(cert) => cert,
            None => self_signed(&pair, &rng, &spki, host)?,
        };
        Ok(Identity { pkcs8, cert, spki })
    }

    /// What gizlet.io and computers know the handheld by: the SHA-256 of
    /// its key's SubjectPublicKeyInfo (DER), in lowercase hex.
    pub fn key(&self) -> String {
        ring::digest::digest(&ring::digest::SHA256, &self.spki).as_ref().iter().map(|b| format!("{b:02x}")).collect()
    }

    pub fn cert(&self) -> &[u8] {
        &self.cert
    }

    pub fn pkcs8(&self) -> &[u8] {
        &self.pkcs8
    }

    /// The saved key, if there is one that can be read.
    pub fn load(prefix: &Path) -> Option<Identity> {
        let saved: Saved = serde_json::from_slice(&std::fs::read(Self::path(prefix)).ok()?).ok()?;
        let pkcs8 = STANDARD.decode(saved.pkcs8).ok()?;
        let cert = STANDARD.decode(saved.cert).ok()?;
        Identity::from_parts(pkcs8, Some(cert), "").ok()
    }

    fn save(&self, prefix: &Path) -> std::io::Result<()> {
        let saved = Saved { pkcs8: STANDARD.encode(&self.pkcs8), cert: STANDARD.encode(&self.cert) };
        write_private(&Self::path(prefix), &serde_json::to_vec(&saved)?)
    }

    /// A new key in place of any other, as at sign-in.
    pub fn renew(prefix: &Path, host: &str) -> Result<Identity, String> {
        let _lock = lock(prefix)?;
        let identity = Identity::generate(host)?;
        identity.save(prefix).map_err(|e| format!("{}: {e}", Self::path(prefix).display()))?;
        Ok(identity)
    }

    /// The saved key, made now if there is none, as for a handheld that was
    /// signed in before it had one.
    pub fn ensure(prefix: &Path, host: &str) -> Result<Identity, String> {
        if let Some(identity) = Identity::load(prefix) {
            return Ok(identity);
        }
        let _lock = lock(prefix)?;
        if let Some(identity) = Identity::load(prefix) {
            return Ok(identity);
        }
        let identity = Identity::generate(host)?;
        identity.save(prefix).map_err(|e| format!("{}: {e}", Self::path(prefix).display()))?;
        Ok(identity)
    }

    /// Forgets the key, as at sign-out: no ticket names this handheld any more.
    pub fn remove(prefix: &Path) {
        let _ = std::fs::remove_file(Self::path(prefix));
    }
}

fn lock(prefix: &Path) -> Result<std::fs::File, String> {
    let dir = store_dir(prefix);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let lock = std::fs::File::options().create(true).truncate(false).write(true).open(dir.join(".lan-key.lock")).map_err(|e| e.to_string())?;
    lock.lock().map_err(|e| e.to_string())?;
    Ok(lock)
}

/// Writes a file only its owner can read, replacing it whole.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    std::fs::rename(&tmp, path)
}

/// DER: a tag, its length and its content.
fn tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let n = content.len();
    let mut out = vec![tag];
    if n < 0x80 {
        out.push(n as u8);
    } else if n < 0x100 {
        out.extend([0x81, n as u8]);
    } else {
        out.extend([0x82, (n >> 8) as u8, n as u8]);
    }
    out.extend_from_slice(content);
    out
}

fn seq(parts: &[&[u8]]) -> Vec<u8> {
    tlv(0x30, &parts.concat())
}

const OID_EC_PUBLIC_KEY: &[u8] = &[0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
const OID_P256: &[u8] = &[0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];
const OID_ECDSA_SHA256: &[u8] = &[0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02];
const OID_COMMON_NAME: &[u8] = &[0x06, 0x03, 0x55, 0x04, 0x03];
const OID_SUBJECT_ALT_NAME: &[u8] = &[0x06, 0x03, 0x55, 0x1d, 0x11];

/// The SubjectPublicKeyInfo of a P-256 public key (an uncompressed point).
fn spki(point: &[u8]) -> Vec<u8> {
    let algorithm = seq(&[OID_EC_PUBLIC_KEY, OID_P256]);
    seq(&[&algorithm, &tlv(0x03, &[&[0u8][..], point].concat())])
}

/// A self-signed X.509 v3 certificate for the key: valid from 2000 to 9999,
/// so a clock that is wrong does not matter; computers check its key alone.
fn self_signed(pair: &EcdsaKeyPair, rng: &SystemRandom, spki: &[u8], host: &str) -> Result<Vec<u8>, String> {
    let host = if valid_host(host) { host.to_ascii_lowercase() } else { "gizlet".to_string() };
    let mut serial = [0u8; 16];
    rng.fill(&mut serial).map_err(|_| "no random numbers".to_string())?;
    serial[0] = (serial[0] & 0x7f) | 0x40;
    let algorithm = seq(&[OID_ECDSA_SHA256]);
    let name = seq(&[&tlv(0x31, &seq(&[OID_COMMON_NAME, &tlv(0x0c, host.as_bytes())]))]);
    let validity = seq(&[&tlv(0x17, b"000101000000Z"), &tlv(0x18, b"99991231235959Z")]);
    let alt_names = seq(&[&tlv(0x82, format!("{host}.local").as_bytes())]);
    let extensions = tlv(0xa3, &seq(&[&seq(&[OID_SUBJECT_ALT_NAME, &tlv(0x04, &alt_names)])]));
    let tbs = seq(&[&tlv(0xa0, &tlv(0x02, &[2])), &tlv(0x02, &serial), &algorithm, &name, &validity, &name, spki, &extensions]);
    let signature = pair.sign(rng, &tbs).map_err(|_| "cannot sign the certificate".to_string())?;
    Ok(seq(&[&tbs, &algorithm, &tlv(0x03, &[&[0u8][..], signature.as_ref()].concat())]))
}

/// Whether Wi-Fi Access is on, and whether browsers may sign in: one pair
/// of switches for the whole handheld.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteSettings {
    #[serde(default = "on_by_default")]
    pub enabled: bool,
    /// Browser Access: browsers connect over plain HTTP, so they may sign in
    /// only once someone switches this on.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub browsers: bool,
}

/// On Gizlet OS, Wi-Fi Access is on once the handheld is signed in, until
/// switched off; a computer serves only once switched on.
fn on_by_default() -> bool {
    cfg!(feature = "gizlet-os")
}

impl Default for RemoteSettings {
    fn default() -> RemoteSettings {
        RemoteSettings { enabled: on_by_default(), browsers: false }
    }
}

impl RemoteSettings {
    pub fn path(prefix: &Path) -> PathBuf {
        prefix.join("device/settings/remote.json")
    }

    /// The saved switch, or the default when there is none or it cannot be read.
    pub fn load(prefix: &Path) -> RemoteSettings {
        std::fs::read(Self::path(prefix)).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
    }

    pub fn save(&self, prefix: &Path) -> std::io::Result<()> {
        gizlet_base::write_atomic(&Self::path(prefix), &serde_json::to_vec(self)?)
    }
}

/// What the handheld tells gizlet.io about Wi-Fi Access (`lan` in
/// `PUT /api/v1/me/device`): its LAN key, made now if it has none, its name,
/// its addresses and whether the switch is on. None when its name cannot be
/// reported or no key can be made.
pub fn lan_report(prefix: &Path) -> Option<LanReport> {
    let host = lan_host();
    if !valid_host(&host) {
        return None;
    }
    let identity = match Identity::ensure(prefix, &host) {
        Ok(identity) => identity,
        Err(error) => {
            eprintln!("gizlet remote: {error}");
            return None;
        }
    };
    Some(LanReport { key: identity.key(), host, addresses: lan_addresses(), access: RemoteSettings::load(prefix).enabled })
}

/// The name the handheld reports, as mDNS announces it: its hostname, without
/// the `.local` a Mac's has.
pub fn lan_host() -> String {
    let host = gizlet_base::machine::hostname();
    let host = host.trim();
    host.strip_suffix(".local").unwrap_or(host).to_string()
}

/// `lan` of `PUT /api/v1/me/device`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LanReport {
    pub key: String,
    pub host: String,
    pub addresses: Vec<String>,
    pub access: bool,
}

/// The addresses computers may reach the handheld at: each Wi-Fi and
/// Ethernet connection's IPv4 and global IPv6 addresses, at most 8.
pub fn lan_addresses() -> Vec<String> {
    let mut out = Vec::new();
    for link in gizlet_base::network::links() {
        if matches!(link.kind, gizlet_base::network::Kind::Cellular) {
            continue;
        }
        for ip in link.addresses {
            let usable = match ip {
                std::net::IpAddr::V4(ip) => !ip.is_loopback() && !ip.is_link_local() && !ip.is_unspecified(),
                std::net::IpAddr::V6(ip) => !ip.is_loopback() && !ip.is_unspecified() && ip.segments()[0] & 0xffc0 != 0xfe80,
            };
            let ip = ip.to_string();
            if usable && !out.contains(&ip) {
                out.push(ip);
            }
        }
    }
    // IPv4 first: it is what most networks route between devices.
    out.sort_by_key(|ip| ip.contains(':'));
    out.truncate(8);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_is_kept_owner_only_and_renewed_at_sign_in() {
        let prefix = gizlet_base::testing::temp("lan-identity");
        assert!(Identity::load(&prefix).is_none());
        let made = Identity::ensure(&prefix, "gizlet-a1b2").unwrap();
        let key = made.key();
        assert_eq!(key.len(), 64);
        assert!(key.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
        assert_eq!(Identity::ensure(&prefix, "gizlet-a1b2").unwrap().key(), key, "kept");
        assert_eq!(Identity::load(&prefix).unwrap().cert(), made.cert());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(Identity::path(&prefix)).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let renewed = Identity::renew(&prefix, "gizlet-a1b2").unwrap();
        assert_ne!(renewed.key(), key);
        assert_eq!(Identity::load(&prefix).unwrap().key(), renewed.key());
        Identity::remove(&prefix);
        assert!(Identity::load(&prefix).is_none());
        let _ = std::fs::remove_dir_all(&prefix);
    }

    #[test]
    fn the_key_names_the_certificate_s_public_key() {
        let identity = Identity::generate("Gizlet-A1B2").unwrap();
        // The certificate holds the SubjectPublicKeyInfo whose SHA-256 is the key.
        let cert = identity.cert();
        assert!(cert.windows(identity.spki.len()).any(|w| w == identity.spki.as_slice()));
        assert_eq!(identity.spki.len(), 91, "P-256 SPKI");
        assert!(cert.windows(b"gizlet-a1b2.local".len()).any(|w| w == b"gizlet-a1b2.local"));
        // The same as openssl reads it, where openssl is here.
        let dir = gizlet_base::testing::temp("lan-openssl");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("cert.der"), cert).unwrap();
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg("openssl x509 -inform der -in cert.der -noout -pubkey | openssl pkey -pubin -outform der | openssl dgst -sha256 -r")
            .current_dir(&dir)
            .output();
        let has_openssl = std::process::Command::new("openssl").arg("version").output().is_ok_and(|o| o.status.success());
        if has_openssl {
            let out = out.unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            let text = String::from_utf8_lossy(&out.stdout);
            assert_eq!(text.split_whitespace().next(), Some(identity.key().as_str()), "{text}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_handheld_says_its_name_and_addresses() {
        assert!(valid_host("gizlet-a1b2") && !valid_host("") && !valid_host("a.b") && !valid_host(&"a".repeat(64)));
        let addresses = lan_addresses();
        assert!(addresses.len() <= 8);
        assert!(addresses.iter().all(|a| a.parse::<std::net::IpAddr>().is_ok_and(|ip| !ip.is_loopback())), "{addresses:?}");
    }
}
