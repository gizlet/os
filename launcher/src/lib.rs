//! App management and settings shared by the launcher and its command line.

pub mod ai;
pub mod apps;
pub mod audio_route;
pub mod bluetooth;
pub mod cast;
pub mod cli;
pub mod inbox;
pub mod input_resolve;
pub mod machine;
pub mod network;
pub mod osd;
pub mod ota;
pub mod parental;
pub mod print;
pub mod profiles;
mod region_timezones;
pub mod remote;
pub mod services;
pub mod settings;
pub mod sites;
pub mod splash;
pub mod store;
pub mod store_jobs;
mod supervise;
#[cfg(unix)]
pub mod system_ui;
pub mod usb;

fn write_atomic(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::{fs, io::Write};

    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut file = fs::File::create(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::rename(&tmp, path)
}
