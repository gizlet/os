//! `gizlet-system-ui`: this program with `--system-ui` (`--volume-keys` is the
//! same, for older base systems). It runs for the whole session, apart from
//! the Launcher, as root:
//!
//! - the FN system menu ([`menu`], drawn by [`draw`]) and the volume capsule
//!   on the kernel's overlay plane (`/dev/gizlet-osd`), above any app;
//! - the volume keys, and the media keys of headphones and Bluetooth;
//! - the media sessions apps and Store services report on `app.sock`, which
//!   one is current, and who gets interrupted (`gizlet_launcher::system_ui`);
//! - the app that plays in the background, and gizlet-power's `playing`
//!   lease while something plays;
//! - where sound goes when a Bluetooth speaker takes over
//!   (`gizlet_launcher::audio_route`).

mod download;
pub mod draw;
pub mod menu;
#[cfg(all(target_os = "linux", feature = "gizlet-os"))]
pub mod service;
