//! Parental controls: a PIN, the profiles that run in kids mode, and the apps
//! each of them may open. They belong to the device, in
//! `<prefix>/device/settings/parental.ini`, outside every profile's folder:
//!
//! ```text
//! pin = SALT:SHA256
//! child = PROFILE-ID
//! allow = PROFILE-ID APP-ID
//! ```
//!
//! A child profile may open only the apps listed for it; an app installed
//! later needs a parent to allow it. Other profiles may open every app. The
//! limits hold only while a PIN is set, so a child is never kept in kids mode
//! without a way for a parent to leave it.

use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::{fmt, fs, io};
use std::path::{Path, PathBuf};

/// The shortest and longest PIN, in digits.
pub const PIN_DIGITS: (usize, usize) = (4, 8);

/// Wrong PINs in a row that are allowed before each further try waits.
pub const FREE_TRIES: u32 = 5;

/// How long to wait after `failures` wrong PINs in a row: nothing for the
/// first [`FREE_TRIES`], then 30 seconds, doubling up to ten minutes.
pub fn pin_wait(failures: u32) -> f64 {
    match failures.checked_sub(FREE_TRIES) {
        None => 0.0,
        Some(extra) => (30.0 * 2f64.powi(extra.min(5) as i32)).min(600.0),
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Parental {
    /// The PIN's salt and the SHA-256 of the salt and the PIN, both in hex.
    pin: Option<(String, String)>,
    /// Each child profile, by ID, with the apps it may open.
    children: BTreeMap<String, BTreeSet<String>>,
}

/// What is wrong with `pin` as a new PIN, if anything.
pub fn pin_problem(pin: &str) -> Option<&'static str> {
    let digits = pin.chars().count();
    if !pin.chars().all(|c| c.is_ascii_digit()) || digits < PIN_DIGITS.0 || digits > PIN_DIGITS.1 {
        return Some("the PIN must be 4 to 8 digits");
    }
    None
}

fn hash(salt: &str, pin: &str) -> String {
    Sha256::digest(format!("{salt}:{pin}").as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

fn salt() -> String {
    let mut bytes = [0u8; 16];
    let random = std::fs::File::open("/dev/urandom").and_then(|mut f| io::Read::read_exact(&mut f, &mut bytes));
    if random.is_err() {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        bytes.copy_from_slice(&Sha256::digest(format!("{now} {}", std::process::id()).as_bytes())[..16]);
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

impl Parental {
    /// `<prefix>/device/settings/parental.ini`.
    pub fn path_in(prefix: &Path) -> PathBuf {
        prefix.join("device/settings/parental.ini")
    }

    /// The settings of [`crate::apps::prefix`].
    pub fn path() -> PathBuf {
        Parental::path_in(&crate::apps::prefix())
    }

    /// Reads the file; unknown lines are skipped, and a missing file means no controls.
    pub fn parse(text: &str) -> Parental {
        let mut p = Parental::default();
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else { continue };
            let value = value.trim();
            match key.trim() {
                "pin" => {
                    if let Some((salt, digest)) = value.split_once(':') {
                        if !salt.is_empty() && digest.len() == 64 {
                            p.pin = Some((salt.into(), digest.into()));
                        }
                    }
                }
                "child" if crate::profiles::is_valid_id(value) => {
                    p.children.entry(value.into()).or_default();
                }
                "allow" => {
                    if let Some((profile, app)) = value.split_once(char::is_whitespace) {
                        let app = app.trim();
                        if crate::profiles::is_valid_id(profile) && crate::apps::is_valid_id(app) {
                            p.children.entry(profile.into()).or_default().insert(app.into());
                        }
                    }
                }
                _ => {}
            }
        }
        p
    }

    pub fn render(&self) -> String {
        let mut text = String::from("# Gizlet parental controls. Choose a profile in Settings → Profiles to change them.\n");
        if let Some((salt, digest)) = &self.pin {
            text.push_str(&format!("pin = {salt}:{digest}\n"));
        }
        for (profile, apps) in &self.children {
            text.push_str(&format!("child = {profile}\n"));
            for app in apps {
                text.push_str(&format!("allow = {profile} {app}\n"));
            }
        }
        text
    }

    pub fn load(path: &Path) -> Parental {
        Self::read(path).unwrap_or_default()
    }

    pub fn read(path: &Path) -> io::Result<Parental> {
        match fs::read_to_string(path) {
            Ok(text) => Ok(Self::parse(&text)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error),
        }
    }

    /// Writes the file through a temporary one, so a power cut keeps the old copy.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, self.render())?;
        std::fs::rename(&tmp, path)?;
        crate::apps::sync();
        Ok(())
    }

    pub fn has_pin(&self) -> bool {
        self.pin.is_some()
    }

    /// Sets a new PIN of 4 to 8 digits.
    pub fn set_pin(&mut self, pin: &str) -> Result<(), &'static str> {
        if let Some(problem) = pin_problem(pin) {
            return Err(problem);
        }
        let salt = salt();
        let digest = hash(&salt, pin);
        self.pin = Some((salt, digest));
        Ok(())
    }

    /// Whether `pin` is the PIN; false while none is set.
    pub fn check_pin(&self, pin: &str) -> bool {
        self.pin.as_ref().is_some_and(|(salt, digest)| hash(salt, pin) == *digest)
    }

    pub fn verify_pin(&self, prefix: &Path, pin: &str) -> Result<(), PinError> {
        let attempts = Self::path_in(prefix).with_extension("attempts");
        let lock = fs::File::options().write(true).create(true).truncate(false).open(attempts.with_extension("lock"))?;
        lock.lock()?;
        let (failures, retry_at) = read_attempts(&attempts)?;
        let now = epoch_seconds();
        let wait = remaining_wait(failures, retry_at, now);
        if wait > 0 {
            return Err(PinError::Wait(wait));
        }
        if self.check_pin(pin) {
            if failures != 0 {
                fs::remove_file(attempts)?;
            }
            return Ok(());
        }
        let failures = failures.saturating_add(1);
        let retry_at = now + pin_wait(failures) as u64;
        let staging = attempts.with_extension("attempts.new");
        fs::write(&staging, format!("{failures} {retry_at}\n"))?;
        fs::rename(staging, attempts)?;
        Err(PinError::Wrong)
    }

    pub fn is_child(&self, profile: &str) -> bool {
        self.children.contains_key(profile)
    }

    /// Whether `profile` runs in kids mode: it is a child profile and a PIN is set.
    pub fn kids(&self, profile: &str) -> bool {
        self.has_pin() && self.is_child(profile)
    }

    /// The child profiles, by ID.
    pub fn children(&self) -> impl Iterator<Item = &str> {
        self.children.keys().map(String::as_str)
    }

    /// Makes `profile` a child profile, which may open no app until one is
    /// allowed, or an ordinary one again, forgetting its apps.
    pub fn set_child(&mut self, profile: &str, child: bool) {
        if child {
            self.children.entry(profile.into()).or_default();
        } else {
            self.children.remove(profile);
        }
    }

    /// Whether `profile` may open the app `app`: always outside kids mode.
    pub fn allowed(&self, profile: &str, app: &str) -> bool {
        !self.has_pin() || self.children.get(profile).is_none_or(|apps| apps.contains(app))
    }

    pub fn set_allowed(&mut self, profile: &str, app: &str, allowed: bool) {
        let Some(apps) = self.children.get_mut(profile) else { return };
        if allowed {
            apps.insert(app.into());
        } else {
            apps.remove(app);
        }
    }
}

#[derive(Debug)]
pub enum PinError {
    Wrong,
    Wait(u64),
    Io(io::Error),
}

impl From<io::Error> for PinError {
    fn from(error: io::Error) -> Self { Self::Io(error) }
}

impl fmt::Display for PinError {
    fn fmt(&self, writer: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Wrong => write!(writer, "wrong parent PIN"),
            Self::Wait(seconds) => write!(writer, "try the parent PIN again in {seconds} seconds"),
            Self::Io(error) => write!(writer, "cannot check the parent PIN: {error}"),
        }
    }
}

fn epoch_seconds() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs()
}

fn read_attempts(path: &Path) -> io::Result<(u32, u64)> {
    match fs::read_to_string(path) {
        Ok(text) => text.trim().split_once(' ')
            .and_then(|(count, until)| Some((count.parse().ok()?, until.parse().ok()?)))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid PIN retry state")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok((0, 0)),
        Err(error) => Err(error),
    }
}

pub fn pin_wait_left(prefix: &Path) -> u64 {
    read_attempts(&Parental::path_in(prefix).with_extension("attempts"))
        .map_or(0, |(failures, until)| remaining_wait(failures, until, epoch_seconds()))
}

fn remaining_wait(failures: u32, until: u64, now: u64) -> u64 {
    let remaining = until.saturating_sub(now);
    if remaining <= pin_wait(failures) as u64 { remaining } else { 0 }
}

/// Refuses to run `app` when the current profile under `prefix` is a child
/// profile that a parent has not allowed it.
pub fn check_launch(prefix: &Path, app: &str) -> Result<(), String> {
    let parental = Parental::read(&Parental::path_in(prefix)).map_err(|error| format!("cannot read parental controls: {error}"))?;
    if parental.children.is_empty() || !parental.has_pin() {
        return Ok(());
    }
    let profile = crate::profiles::Profiles::new(prefix.to_path_buf()).current_id()?;
    if parental.allowed(&profile, app) {
        Ok(())
    } else {
        Err(format!("{app} is not allowed in this profile. A parent can allow it in Settings → Profiles."))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KID: &str = "0123456789abcdef";

    #[test]
    fn a_child_profile_opens_only_the_apps_allowed_for_it() {
        let mut p = Parental::default();
        p.set_pin("1234").unwrap();
        assert!(p.allowed(KID, "dev.example.game"), "without controls every app opens");
        p.set_child(KID, true);
        assert!(p.kids(KID));
        assert!(!p.allowed(KID, "dev.example.game"), "a new child profile opens nothing");
        p.set_allowed(KID, "dev.example.game", true);
        assert!(p.allowed(KID, "dev.example.game"));
        assert!(!p.allowed(KID, "dev.example.other"), "another app needs its own permission");
        assert!(p.allowed("fedcba9876543210", "dev.example.other"), "other profiles are not limited");
        p.set_allowed(KID, "dev.example.game", false);
        assert!(!p.allowed(KID, "dev.example.game"));
        p.set_child(KID, false);
        assert!(p.allowed(KID, "dev.example.game"));
    }

    #[test]
    fn without_a_pin_a_child_profile_is_not_limited() {
        let mut p = Parental::parse("child = 0123456789abcdef\n");
        assert!(p.is_child(KID));
        assert!(!p.kids(KID), "no parent could leave kids mode without a PIN");
        assert!(p.allowed(KID, "dev.example.game"));
        p.set_pin("1234").unwrap();
        assert!(p.kids(KID));
        assert!(!p.allowed(KID, "dev.example.game"));
    }

    #[test]
    fn wrong_pins_wait_longer_and_longer() {
        assert_eq!(pin_wait(0), 0.0);
        assert_eq!(pin_wait(FREE_TRIES - 1), 0.0);
        assert_eq!(pin_wait(FREE_TRIES), 30.0);
        assert_eq!(pin_wait(FREE_TRIES + 1), 60.0);
        assert_eq!(pin_wait(FREE_TRIES + 40), 600.0);
        assert_eq!(remaining_wait(FREE_TRIES, 130, 110), 20);
        assert_eq!(remaining_wait(FREE_TRIES, 130, 1), 0, "a clock reset must not lock a parent out");
    }

    #[test]
    fn the_pin_is_kept_as_a_salted_hash() {
        let mut p = Parental::default();
        assert!(!p.check_pin("1234"), "no PIN matches while none is set");
        assert_eq!(p.set_pin("12a4"), Err("the PIN must be 4 to 8 digits"));
        assert_eq!(p.set_pin("123"), Err("the PIN must be 4 to 8 digits"));
        assert_eq!(p.set_pin("123456789"), Err("the PIN must be 4 to 8 digits"));
        p.set_pin("2468").unwrap();
        assert!(p.check_pin("2468"));
        assert!(!p.check_pin("2469"));
        assert!(!p.render().contains("2468"), "the PIN itself is never written");
    }

    #[test]
    fn settings_round_trip_and_skip_bad_lines() {
        let mut p = Parental::default();
        p.set_pin("1357").unwrap();
        p.set_child(KID, true);
        p.set_allowed(KID, "dev.example.game", true);
        let read = Parental::parse(&p.render());
        assert_eq!(read, p);
        assert!(read.check_pin("1357"));
        let mut odd = Parental::parse("child = ../x\nallow = 0123456789abcdef ../bad\nallow = 0123456789abcdef dev.example.ok\npin = nonsense\n");
        assert!(!odd.has_pin());
        assert_eq!(odd.children().collect::<Vec<_>>(), [KID]);
        odd.set_pin("1234").unwrap();
        assert!(odd.allowed(KID, "dev.example.ok"));
        assert!(!odd.allowed(KID, "../bad"));
    }

    #[test]
    fn a_launch_is_checked_against_the_current_profile() {
        let prefix = std::env::temp_dir().join(format!("gizlet-parental-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&prefix);
        let profiles = crate::profiles::Profiles::new(prefix.clone());
        let parent = profiles.current().unwrap();
        let kid = profiles.create("Kid").unwrap();
        let mut p = Parental::default();
        p.set_pin("1234").unwrap();
        p.set_child(&kid.id, true);
        p.set_allowed(&kid.id, "dev.example.game", true);
        p.save(&Parental::path_in(&prefix)).unwrap();
        assert!(check_launch(&prefix, "dev.example.other").is_ok(), "{} is not a child profile", parent.label());
        crate::profiles::prepare_switch(&crate::apps::Library::new(prefix.clone()), &profiles, &kid.id, None).unwrap();
        assert!(check_launch(&prefix, "dev.example.game").is_ok());
        let refused = check_launch(&prefix, "dev.example.other").unwrap_err();
        assert!(refused.contains("not allowed"), "{refused}");
        let _ = std::fs::remove_dir_all(prefix);
    }
}
