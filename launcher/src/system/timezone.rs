//! Keeps auto mode compatible with the installed base: gizlet-switch reads
//! the normal timezone path at boot and replaces it on a manual selection.
//! When no timezone file exists yet (a fresh card), auto mode is enabled by
//! default and materializes the `timezone -> timezone-auto` link once a region
//! is detected.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

const EFFECTIVE: &str = "timezone";
const AUTOMATIC: &str = "timezone-auto";

pub(super) struct AutoZone {
    settings: PathBuf,
}

impl AutoZone {
    pub(super) fn new(settings: PathBuf) -> Self {
        Self { settings }
    }

    pub(super) fn is_linked(&self) -> bool {
        fs::read_link(self.settings.join(EFFECTIVE)).is_ok_and(|target| target == Path::new(AUTOMATIC))
    }

    pub(super) fn enabled(&self) -> bool {
        match fs::read_link(self.settings.join(EFFECTIVE)) {
            Ok(target) => target == Path::new(AUTOMATIC),
            Err(error) if error.kind() == io::ErrorKind::NotFound => true,
            Err(_) => false,
        }
    }

    pub(super) fn enable(&self, current: &str) -> io::Result<()> {
        if self.is_linked() {
            return Ok(());
        }
        self.save(current)?;
        let temporary = self.settings.join(format!(".{EFFECTIVE}.{}", std::process::id()));
        match fs::remove_file(&temporary) {
            Ok(()) => (),
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => return Err(error),
        }
        symlink(AUTOMATIC, &temporary)?;
        let result = fs::rename(&temporary, self.settings.join(EFFECTIVE));
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        result?;
        File::open(&self.settings)?.sync_all()
    }

    pub(super) fn update(&self, zone: &str) -> io::Result<bool> {
        if self.is_linked() {
            self.save(zone)?;
            return Ok(self.is_linked());
        }
        if !self.enabled() {
            return Ok(false);
        }
        self.save(zone)?;
        match symlink(AUTOMATIC, self.settings.join(EFFECTIVE)) {
            Ok(()) => {
                File::open(&self.settings)?.sync_all()?;
                Ok(self.is_linked())
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(self.is_linked()),
            Err(error) => Err(error),
        }
    }

    fn save(&self, zone: &str) -> io::Result<()> {
        fs::create_dir_all(&self.settings)?;
        let temporary = self.settings.join(format!(".{AUTOMATIC}.{}", std::process::id()));
        let result = (|| {
            let mut file = File::create(&temporary)?;
            writeln!(file, "{zone}")?;
            file.sync_all()?;
            fs::rename(&temporary, self.settings.join(AUTOMATIC))?;
            File::open(&self.settings)?.sync_all()
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        result
    }
}

pub(super) fn valid_zone(directory: &Path, zone: &str) -> bool {
    let mut header = [0; 4];
    zone.contains('/')
        && zone.split('/').all(|part| !part.is_empty() && part.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'+')
        }))
        && !zone.starts_with("posix/")
        && !zone.starts_with("right/")
        && File::open(directory.join(zone)).and_then(|mut file| file.read_exact(&mut header)).is_ok()
        && &header == b"TZif"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_zone_is_default_when_unset_and_a_manual_write_disables_it() {
        let directory = std::env::temp_dir().join(format!("gizlet-timezone-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir(&directory).unwrap();
        let zone = AutoZone::new(directory.clone());

        // Fresh settings directory: automatic mode is active by default and
        // materializes the symlink on the first detected zone.
        assert!(zone.enabled());
        assert!(!zone.is_linked());
        assert!(zone.update("Asia/Shanghai").unwrap());
        assert!(zone.is_linked());
        assert_eq!(fs::read_to_string(directory.join(EFFECTIVE)).unwrap(), "Asia/Shanghai\n");

        // A manual regular file disables automatic mode and resists updates.
        fs::write(directory.join("timezone.new"), "America/New_York\n").unwrap();
        fs::rename(directory.join("timezone.new"), directory.join(EFFECTIVE)).unwrap();
        assert!(!zone.enabled());
        assert!(!zone.is_linked());
        assert!(!zone.update("Asia/Tokyo").unwrap());
        assert_eq!(fs::read_to_string(directory.join(EFFECTIVE)).unwrap(), "America/New_York\n");

        // Explicitly re-enabling auto mode preserves the current zone and survives restart.
        zone.enable("America/New_York").unwrap();
        assert_eq!(fs::read_to_string(directory.join(EFFECTIVE)).unwrap(), "America/New_York\n");
        let restarted = AutoZone::new(directory.clone());
        assert!(restarted.enabled());
        assert!(restarted.is_linked());
        assert!(restarted.update("Asia/Tokyo").unwrap());
        assert_eq!(fs::read_to_string(directory.join(EFFECTIVE)).unwrap(), "Asia/Tokyo\n");

        assert!(!valid_zone(&directory, "America/New_York"));
        fs::create_dir(directory.join("America")).unwrap();
        fs::write(directory.join("America/New_York"), b"TZif").unwrap();
        assert!(valid_zone(&directory, "America/New_York"));
        assert!(!valid_zone(&directory, "America/../America/New_York"));

        fs::remove_dir_all(directory).unwrap();
    }
}
