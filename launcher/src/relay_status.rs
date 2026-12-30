//! What `gizlet usb-relay serve` says of the computer that shares its network over USB.

use serde::{Deserialize, Serialize};
use std::io;
use std::path::Path;

pub const STATUS_PATH: &str = "/run/gizlet/usb-relay.json";

/// Live runtime status written by `gizlet usb-relay serve` to `/run/gizlet/usb-relay.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayStatus {
    pub connected: bool,
    pub host: String,
    pub os: String,
    pub sharing: bool,
    #[serde(default)]
    pub peer_ip: Option<String>,
    #[serde(default)]
    pub rx_bytes: u64,
    #[serde(default)]
    pub tx_bytes: u64,
    #[serde(default)]
    pub gamepad_available: bool,
    #[serde(default)]
    pub gamepad_active: bool,
}

impl RelayStatus {
    pub fn read_from(path: &Path) -> Option<Self> {
        let bytes = std::fs::read(path).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    pub fn write_to(&self, path: &Path) -> io::Result<()> {
        let bytes = serde_json::to_vec(self).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        crate::write_readable(path, &bytes)
    }
}

pub fn read() -> Option<RelayStatus> {
    RelayStatus::read_from(Path::new(STATUS_PATH))
}

pub fn clear() {
    let _ = std::fs::remove_file(STATUS_PATH);
}
