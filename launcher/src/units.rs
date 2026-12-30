//! What the systemd units Gizlet writes and starts have in common: the command they run, and the
//! paths that may be written into them.

use std::path::{Path, PathBuf};

/// The command a unit runs: `/usr/bin/gizlet` on Gizlet OS, which runs the
/// CLI of the Launcher release selected at boot; elsewhere this program,
/// the CLI or the launcher, which both take `service exec ID`.
pub fn cli_path() -> Result<PathBuf, String> {
    if cfg!(feature = "gizlet-os") {
        return Ok(PathBuf::from("/usr/bin/gizlet"));
    }
    std::env::current_exe().map_err(|e| format!("cannot find the gizlet command: {e}"))
}

/// `path`, if it has only characters that may be written into a unit file as they are.
pub fn safe_path(path: &Path) -> Option<&str> {
    let text = path.to_str()?;
    (text.starts_with('/') && text.bytes().all(|b| b.is_ascii_alphanumeric() || b"/._-+".contains(&b))).then_some(text)
}
