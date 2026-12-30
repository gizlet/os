//! Gizlet OS's system UI service and what talks to it.
//!
//! `gizlet-system-ui` (this program with `--system-ui`) runs for the whole
//! session, apart from the Launcher: it draws the FN system menu and the
//! volume capsule on the kernel's overlay plane, keeps the media sessions apps
//! report, keeps the app that plays in the background, and holds
//! gizlet-power's `playing` lease while something plays. See the Launcher's
//! README, "Background audio" and "System menu".
//!
//! - [`proto`]: the line protocols of `app.sock` and `system-ui.sock`.
//! - [`sessions`]: media sessions, the current one, and interruptions.
//! - [`client`]: what the Launcher and `gizlet run` use to reach the service.
//! - [`avrcp`]: the player Bluetooth devices control and show.

pub mod avrcp;
pub mod client;
pub mod proto;
pub mod sessions;

/// Where apps and Store services connect: their media session and lifecycle.
pub const APP_SOCKET: &str = "/run/gizlet/app.sock";
/// Where the Launcher, each `gizlet run` and the CLI connect.
pub const CONTROL_SOCKET: &str = "/run/gizlet/system-ui.sock";
/// The app in the background, so a restarted service finds it again.
pub const BACKGROUND_FILE: &str = "/run/gizlet/system-ui/background";
/// After how long paused or stopped in the background an app is ended.
pub const BACKGROUND_IDLE_LIMIT_SECS: u64 = 600;
/// How long an app has to answer `background` or `foreground`.
pub const HANDOFF_TIMEOUT_MS: u64 = 2000;

/// The path of `app.sock`, which `GIZLET_APP_SOCKET` overrides for tests.
pub fn app_socket() -> std::path::PathBuf {
    std::env::var_os("GIZLET_APP_SOCKET").filter(|p| !p.is_empty()).map_or_else(|| APP_SOCKET.into(), Into::into)
}

/// The path of `system-ui.sock`, which `GIZLET_SYSTEM_UI_SOCKET` overrides for tests.
pub fn control_socket() -> std::path::PathBuf {
    std::env::var_os("GIZLET_SYSTEM_UI_SOCKET").filter(|p| !p.is_empty()).map_or_else(|| CONTROL_SOCKET.into(), Into::into)
}
