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
    #[cfg(target_os = "linux")]
    lookup: lookup::Lookup,
}

impl AutoZone {
    pub(super) fn new(settings: PathBuf) -> Self {
        Self {
            settings,
            #[cfg(target_os = "linux")]
            lookup: lookup::Lookup::default(),
        }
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

fn valid_zone(directory: &Path, zone: &str) -> bool {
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

#[cfg(target_os = "linux")]
mod lookup {
    use super::{valid_zone, AutoZone, Path};
    use std::sync::mpsc::{self, Receiver, TryRecvError};
    use std::time::Instant;

    /// The time zone of the public IP belongs to the network: once found it
    /// is looked up again on another network or after
    /// [`sites::MAX_AGE`](gizlet_launcher::sites::MAX_AGE), and a failed
    /// lookup after [`sites::RETRY`](gizlet_launcher::sites::RETRY).
    #[derive(Default)]
    pub(super) struct Lookup {
        /// The network the last lookup ran on, when it finished, and whether it found a zone.
        last: Option<(u64, Instant, bool)>,
        work: Option<(u64, Receiver<Option<String>>)>,
    }

    impl AutoZone {
        pub(in crate::system) fn reset(&mut self) {
            self.lookup = Lookup::default();
        }

        pub(in crate::system) fn poll(&mut self, automatic: bool, network: u64) -> Option<String> {
            if !automatic {
                self.reset();
                return None;
            }
            if let Some((on, work)) = &self.lookup.work {
                let zone = match work.try_recv() {
                    Ok(zone) => zone,
                    Err(TryRecvError::Disconnected) => None,
                    Err(TryRecvError::Empty) => return None,
                };
                self.lookup.last = Some((*on, Instant::now(), zone.is_some()));
                self.lookup.work = None;
                return zone;
            }
            let due = match self.lookup.last {
                Some((on, _, _)) if on != network => true,
                Some((_, at, found)) => {
                    use gizlet_launcher::sites::{MAX_AGE, RETRY};
                    at.elapsed() >= if found { MAX_AGE } else { RETRY }
                }
                None => true,
            };
            if due {
                let (send, work) = mpsc::channel();
                self.lookup.work = Some((network, work));
                std::thread::spawn(move || {
                    let zone = gizlet_launcher::sites::public_time_zone()
                        .filter(|zone| valid_zone(Path::new("/usr/share/zoneinfo"), zone));
                    let _ = send.send(zone);
                });
            }
            None
        }
    }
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
