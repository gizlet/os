//! Asks the player before installing a Store app that another app asked for
//! (`gizlet store install` or `store upgrade` from an app, through the
//! broker). An app cannot answer for the player: it cannot make input devices.

use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::Path;

/// An install an app asked for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallRequest {
    /// The app that asks.
    pub requester_id: String,
    pub requester_name: String,
    /// The Store key of what it asks for, such as `github.com/gizlet/ppsspp`.
    pub target_key: String,
    pub target_name: String,
    pub version: String,
    pub size_bytes: u64,
}

/// What the player answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfirmResult {
    Accepted,
    Declined,
    /// Asked later, by the Launcher when it is back on screen.
    Deferred,
}

/// Asks the player whether to install what `req` names.
///
/// For now the request waits for the Launcher: it is written to
/// `/run/gizlet/confirm/<n>.json`, and the Launcher asks when it is back on
/// screen and queues the install if accepted.
pub fn ask_install(req: &InstallRequest) -> ConfirmResult {
    let dir = Path::new("/run/gizlet/confirm");
    let written = (|| -> std::io::Result<()> {
        std::fs::create_dir_all(dir)?;
        crate::accounts::set_mode(dir, 0o700)?;
        let bytes = serde_json::to_vec_pretty(req).map_err(std::io::Error::other)?;
        let next = std::fs::read_dir(dir)?
            .flatten()
            .filter_map(|e| e.file_name().to_str()?.strip_suffix(".json")?.parse::<u64>().ok())
            .max()
            .map_or(1, |n| n + 1);
        for n in next.. {
            let mut options = std::fs::File::options();
            options.write(true).create_new(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
            match options.open(dir.join(format!("{n}.json"))) {
                Ok(mut file) => return file.write_all(&bytes),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        unreachable!("a free number")
    })();
    match written {
        Ok(()) => ConfirmResult::Deferred,
        Err(e) => {
            eprintln!("gizlet: cannot ask to install {}: {}: {e}", req.target_name, dir.display());
            ConfirmResult::Declined
        }
    }
}
