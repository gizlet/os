//! The System tab: versions and storage, updating the runtime and the
//! Launcher from a file, and restarting.

use serde_json::{json, Value};
use std::path::Path;
use std::process::Command;

/// The command that runs `gizlet update` and `gizlet system`, which only the
/// base system's dispatcher knows.
const GIZLET: &str = "/usr/bin/gizlet";
/// What `systemctl restart` restarts for a new Launcher.
const SESSION: &str = "gizlet-session.service";

/// Versions, the update channel, the host name, the storage of the data
/// partition and the TF2 card, and on Gizlet OS the battery.
pub fn info(prefix: &Path, tf2: Option<&Path>) -> Value {
    let (launcher, runtime) = gizlet_packages::ota::running_tags();
    let launcher = launcher.or_else(gizlet_base::version::launcher_release_tag).unwrap_or_else(|| "development".into());
    let runtime = match runtime {
        Some(tag) => tag,
        None if cfg!(feature = "gizlet-os") => "local".into(),
        None => "-".into(),
    };
    let runtime_sha256 = if cfg!(feature = "gizlet-os") {
        gizlet_packages::ota::running_runtime_sha256(prefix)
    } else {
        None
    };
    let os = std::fs::read_to_string("/etc/os-release").ok()
        .and_then(|text| text.lines().find_map(|l| l.strip_prefix("PRETTY_NAME=")).map(|v| v.trim_matches('"').to_string()));
    let mut storage = Vec::new();
    let data = if cfg!(feature = "gizlet-os") {
        Path::new(gizlet_base::paths::system_data_root()).to_path_buf()
    } else {
        prefix.to_path_buf()
    };
    if let Some(space) = space(&data) {
        storage.push(json!({ "id": "data", "path": data, "fs": space.kind.label(), "free": space.free, "total": space.total }));
    }
    if let Some(tf1) = gizlet_packages::storage_v2::detect_tf1(prefix) {
        if let Some(space) = space(&tf1.public_root) {
            storage.push(json!({ "id": "tf1", "path": tf1.public_root, "fs": space.kind.label(), "free": space.free, "total": space.total }));
        }
    }
    if let Some(card) = tf2.filter(|card| gizlet_packages::files::mounted(card)) {
        if let Some(space) = space(card) {
            storage.push(json!({ "id": "tf2", "path": card, "fs": space.kind.label(), "free": space.free, "total": space.total }));
        }
    }
    json!({
        "base": gizlet_packages::ota::base_tag(),
        "launcher": launcher,
        "runtime": runtime,
        "runtime_sha256": runtime_sha256,
        "channel": gizlet_packages::ota::channel_in(prefix).to_string(),
        "os": os,
        "model": gizlet_base::machine::model(),
        "kernel": gizlet_base::machine::kernel(),
        "gizlet_os": cfg!(feature = "gizlet-os"),
        "storage": storage,
        "battery": battery(),
    })
}

fn space(path: &Path) -> Option<gizlet_packages::files::Space> {
    use std::os::fd::AsRawFd;
    let dir = std::fs::File::open(path).ok()?;
    gizlet_packages::files::space_of(dir.as_raw_fd()).ok()
}

/// Runs `command`, and returns what it printed, or why it failed with what it printed.
fn output(command: &mut Command) -> Result<String, String> {
    let out = command.output().map_err(|e| format!("cannot run {:?}: {e}", command.get_program()))?;
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    let text = text.trim().to_string();
    if out.status.success() {
        Ok(text)
    } else if text.is_empty() {
        Err(format!("{:?} failed ({})", command.get_program(), out.status))
    } else {
        Err(text)
    }
}

fn gizlet_os() -> Result<(), String> {
    if cfg!(feature = "gizlet-os") { Ok(()) } else { Err("this works on Gizlet OS".into()) }
}

/// `gizlet system reload-runtime FILE.sqfs`: apps started after use it.
pub fn reload_runtime(file: &Path) -> Result<String, String> {
    gizlet_os()?;
    output(gizlet_base::process::isolate_child(Command::new(GIZLET).args(["system", "reload-runtime"]).arg(file)))
}

/// `gizlet update FILE.gizlet`: the boot selects a Launcher release, so the
/// signed one runs once the handheld restarts.
pub fn update_launcher(file: &Path) -> Result<String, String> {
    gizlet_os()?;
    output(gizlet_base::process::isolate_child(Command::new(GIZLET).arg("update").arg(file)))
}

/// Restarts the session: the Launcher release this boot selected starts again.
pub fn restart_launcher() -> Result<String, String> {
    gizlet_os()?;
    output(gizlet_base::process::isolate_fds(Command::new("systemctl").args(["restart", "--no-block", SESSION])))
}

pub fn reboot() -> Result<String, String> {
    gizlet_os()?;
    #[cfg(all(target_os = "linux", feature = "gizlet-os"))]
    gizlet_base::manual_time::save_current_if_manual(Path::new(gizlet_base::paths::system_data_root()));
    output(gizlet_base::process::isolate_fds(Command::new("systemctl").arg("reboot")))
}

/// The handheld's battery, `{"percent", "charging"}`, as its status bar shows
/// it; null on a computer, and on a handheld without one.
fn battery() -> Value {
    if !cfg!(feature = "gizlet-os") {
        return Value::Null;
    }
    match gizlet_base::machine::battery_level(Path::new("/sys/class/power_supply")) {
        Some(level) => json!({ "percent": level.percent, "charging": level.charging }),
        None => Value::Null,
    }
}
