//! What the tests of several crates share.

use std::fs;
use std::path::PathBuf;

/// An empty folder for the test NAME, in the system's temporary folder.
pub fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("gizlet-apps-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}
