//! Packages and files: apps, services, the Store, downloads, updates of the system, games and their
//! assets, and the storage they are on.

gizlet_base::same_target!();

pub use gizlet_rom;
pub use gizlet_rom_index;

pub mod apps;
#[cfg(unix)]
pub mod downloads;
#[cfg(unix)]
pub mod files;
pub mod inbox;
pub mod layout;
pub mod local_assets;
pub mod ota;
pub mod permissions;
pub mod rom_catalog;
pub mod rom_index;
pub mod rom_media;
pub mod rom_overrides;
pub mod rom_saves;
pub mod services;
pub mod storage_v2;
pub mod store;
pub mod store_jobs;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
#[cfg(unix)]
pub mod zip;
