//! Keeps auto mode compatible with the installed base: gizlet-switch reads
//! the normal timezone path at boot and replaces it on a manual selection.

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

    pub(super) fn enabled(&self) -> bool {
        fs::read_link(self.settings.join(EFFECTIVE)).is_ok_and(|target| target == Path::new(AUTOMATIC))
    }

    pub(super) fn enable(&self, current: &str) -> io::Result<()> {
        if self.enabled() {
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
        if !self.enabled() {
            return Ok(false);
        }
        self.save(zone)?;
        Ok(self.enabled())
    }

    fn save(&self, zone: &str) -> io::Result<()> {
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
    fn auto_zone_survives_restart_and_a_manual_write_disables_it() {
        let directory = std::env::temp_dir().join(format!("gizlet-timezone-{}", std::process::id()));
        fs::create_dir(&directory).unwrap();
        let zone = AutoZone::new(directory.clone());
        fs::write(directory.join(EFFECTIVE), "Asia/Shanghai\n").unwrap();
        zone.enable("Asia/Shanghai").unwrap();
        assert_eq!(fs::read_to_string(directory.join(EFFECTIVE)).unwrap(), "Asia/Shanghai\n");

        let restarted = AutoZone::new(directory.clone());
        assert!(restarted.enabled());
        assert!(restarted.update("America/New_York").unwrap());
        assert_eq!(fs::read_to_string(directory.join(EFFECTIVE)).unwrap(), "America/New_York\n");
        assert!(!valid_zone(&directory, "America/New_York"));
        fs::create_dir(directory.join("America")).unwrap();
        fs::write(directory.join("America/New_York"), b"TZif").unwrap();
        assert!(valid_zone(&directory, "America/New_York"));
        assert!(!valid_zone(&directory, "America/../America/New_York"));

        fs::write(directory.join("timezone.new"), "America/New_York\n").unwrap();
        fs::rename(directory.join("timezone.new"), directory.join(EFFECTIVE)).unwrap();
        assert!(!restarted.enabled());
        assert!(!restarted.update("Asia/Tokyo").unwrap());
        assert_eq!(fs::read_to_string(directory.join(EFFECTIVE)).unwrap(), "America/New_York\n");
        fs::remove_dir_all(directory).unwrap();
    }
}
