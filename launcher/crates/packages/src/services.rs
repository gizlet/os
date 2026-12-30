//! Installed services: `.gzl` packages whose manifest (schema 2) has kind
//! `service`, background programs with no screen of their own.
//!
//! `gizlet install` places a service beside the apps and registers it with
//! the system's service manager, systemd on Gizlet OS, as
//! `gizlet-service-<id>.service`. The base system is read-only, so the unit
//! lives in `/run/systemd/system` and is written again on every boot by
//! `gizlet service boot` (`gizlet-services.service`), which then starts the
//! services set to start at boot. The unit runs `gizlet service exec <id>`,
//! which prepares the service's folders and environment and replaces itself
//! with the package's entry. A service is a system unit, never a child of the
//! launcher, so it keeps running while the launcher quits for an app or
//! restarts.
//!
//! | Path | Holds |
//! | --- | --- |
//! | `<prefix>/device/packages/services/<id>/` | The package, shared by every profile |
//! | `<profile>/services/<id>/` | Its state and configuration in the current profile (`GIZLET_STATE_DIR`), kept across updates and uninstalls |
//! | `<profile>/enabled-services` | The services the profile starts at boot, one ID a line |
//! | `/run/gizlet-services/<id>/` | Its sockets and other runtime files (`GIZLET_RUNTIME_DIR`), removed when it stops |
//!
//! Only the profile mounted at boot runs services: boot starts the ones it
//! enables, and switching to another profile stops them all first (see
//! [`gizlet_base::profiles`]). Uninstalling stops the service and every process it
//! started, unregisters the unit and deletes the package and its runtime
//! folder; each profile's state stays.

use crate::apps::{self, App, Kind, Library, Manifest};
use gizlet_base::profiles::{Profile, Profiles};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The units of Gizlet services are named `gizlet-service-<id>.service`.
pub const UNIT_PREFIX: &str = "gizlet-service-";
/// Where the units are written: systemd's runtime unit folder, emptied at every boot.
const UNIT_DIR: &str = "/run/systemd/system";
/// Where each service's runtime folder is created: systemd's `RuntimeDirectory=`, under `/run`.
pub const RUN_DIR: &str = "/run/gizlet-services";
/// After starting, how long a service must keep running to count as started.
const PROBATION: Duration = Duration::from_secs(3);

pub fn unit_name(id: &str) -> String {
    format!("{UNIT_PREFIX}{id}.service")
}

/// What systemd reports about a unit.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UnitState {
    /// `loaded`, or `not-found` for a unit that is not registered.
    pub load: String,
    /// `active`, `activating`, `deactivating`, `reloading`, `inactive` or `failed`.
    pub active: String,
    pub sub: String,
    /// How it last ended: `success`, `exit-code`, `signal`, `timeout`, ...
    pub result: String,
    pub pid: u32,
    /// Automatic restarts since it was last started.
    pub restarts: u32,
    /// Its control group while any of its processes remain.
    pub cgroup: String,
}

impl UnitState {
    /// Some process of it may be running.
    pub fn running(&self) -> bool {
        matches!(self.active.as_str(), "active" | "activating" | "deactivating" | "reloading") || !self.cgroup.is_empty()
    }

    /// Why a service that was just started is not running. A service runs
    /// until it is stopped, so exiting at all, even successfully, is a failed start.
    fn start_problem(&self) -> Option<String> {
        let result = if self.result.is_empty() { "unknown" } else { &self.result };
        if self.active == "failed" {
            Some(format!("it failed ({result})"))
        } else if self.sub == "auto-restart" || self.restarts > 0 {
            Some(format!("it exited and is being restarted ({result})"))
        } else if self.active == "inactive" {
            Some(format!("it exited ({result})"))
        } else if self.active == "deactivating" {
            Some(format!("its main process exited and it is stopping ({})", self.sub))
        } else {
            None
        }
    }
}

/// The service manager the units are registered with: [`Systemd`], or a
/// stand-in in tests.
pub trait Manager: Send + Sync {
    /// Whether services can run here, or why not.
    fn available(&self) -> Result<(), String>;
    /// Writes the unit, or removes it when `text` is `None`. True if that changed anything.
    fn write_unit(&self, unit: &str, text: Option<&str>) -> Result<bool, String>;
    /// The Gizlet service units written.
    fn units(&self) -> Vec<String>;
    /// A unit as written, if it is.
    fn read_unit(&self, unit: &str) -> Option<String>;
    /// Makes the manager read the units again.
    fn reload(&self) -> Result<(), String>;
    /// Starts the unit; without `wait`, only queues the start.
    fn start(&self, unit: &str, wait: bool) -> Result<(), String>;
    /// Stops the unit and every process in it.
    fn stop(&self, unit: &str) -> Result<(), String>;
    /// Forgets that the unit failed.
    fn reset_failed(&self, unit: &str);
    fn states(&self, units: &[String]) -> Result<Vec<UnitState>, String>;
    fn probation(&self) -> Duration {
        PROBATION
    }
}

/// systemd, through `systemctl`.
pub struct Systemd {
    units: PathBuf,
}

impl Systemd {
    pub fn new() -> Systemd {
        Systemd { units: PathBuf::from(UNIT_DIR) }
    }

    fn systemctl(&self, args: &[&str]) -> Result<String, String> {
        let mut cmd = Command::new("systemctl");
        cmd.args(args).stdin(Stdio::null());
        let out = gizlet_base::process::isolate_child(&mut cmd)
            .output()
            .map_err(|e| format!("cannot run systemctl: {e}"))?;
        if out.status.success() {
            return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
        }
        let err = String::from_utf8_lossy(&out.stderr);
        let err = err.trim();
        Err(if err.is_empty() { format!("systemctl {} failed ({})", args.join(" "), out.status) } else { err.to_string() })
    }
}

impl Default for Systemd {
    fn default() -> Self {
        Systemd::new()
    }
}

impl Manager for Systemd {
    fn available(&self) -> Result<(), String> {
        // sd_booted(3): systemd is the init system.
        if cfg!(target_os = "linux") && Path::new("/run/systemd/system").is_dir() {
            Ok(())
        } else {
            Err("services run under systemd, as on Gizlet OS, and this system does not run it".into())
        }
    }

    fn write_unit(&self, unit: &str, text: Option<&str>) -> Result<bool, String> {
        let path = self.units.join(unit);
        let Some(text) = text else {
            return match fs::remove_file(&path) {
                Ok(()) => Ok(true),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
                Err(e) => Err(format!("{}: {e}", path.display())),
            };
        };
        if fs::read_to_string(&path).is_ok_and(|old| old == text) {
            return Ok(false);
        }
        let tmp = self.units.join(format!(".{unit}.new"));
        fs::write(&tmp, text).and_then(|()| fs::rename(&tmp, &path)).map_err(|e| {
            let _ = fs::remove_file(&tmp);
            format!("{}: {e}", path.display())
        })?;
        Ok(true)
    }

    fn units(&self) -> Vec<String> {
        let mut units: Vec<String> = fs::read_dir(&self.units)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with(UNIT_PREFIX) && n.ends_with(".service"))
            .collect();
        units.sort();
        units
    }

    fn read_unit(&self, unit: &str) -> Option<String> {
        fs::read_to_string(self.units.join(unit)).ok()
    }

    fn reload(&self) -> Result<(), String> {
        self.systemctl(&["daemon-reload"]).map(drop)
    }

    fn start(&self, unit: &str, wait: bool) -> Result<(), String> {
        let args: &[&str] = if wait { &["start", unit] } else { &["start", "--no-block", unit] };
        self.systemctl(args).map(drop)
    }

    fn stop(&self, unit: &str) -> Result<(), String> {
        self.systemctl(&["stop", unit]).map(drop)
    }

    fn reset_failed(&self, unit: &str) {
        let _ = self.systemctl(&["reset-failed", unit]);
    }

    fn states(&self, units: &[String]) -> Result<Vec<UnitState>, String> {
        if units.is_empty() {
            return Ok(Vec::new());
        }
        let mut args = vec!["show", "--property=Id,LoadState,ActiveState,SubState,Result,MainPID,NRestarts,ControlGroup", "--"];
        args.extend(units.iter().map(String::as_str));
        let out = self.systemctl(&args)?;
        let mut found = std::collections::BTreeMap::new();
        for block in out.split("\n\n") {
            let mut id = String::new();
            let mut state = UnitState::default();
            for line in block.lines() {
                let Some((key, value)) = line.split_once('=') else { continue };
                let value = value.to_string();
                match key {
                    "Id" => id = value,
                    "LoadState" => state.load = value,
                    "ActiveState" => state.active = value,
                    "SubState" => state.sub = value,
                    "Result" => state.result = value,
                    "MainPID" => state.pid = value.parse().unwrap_or(0),
                    "NRestarts" => state.restarts = value.parse().unwrap_or(0),
                    "ControlGroup" => state.cgroup = value,
                    _ => {}
                }
            }
            if !id.is_empty() {
                found.insert(id, state);
            }
        }
        Ok(units
            .iter()
            .map(|u| found.remove(u).unwrap_or_else(|| UnitState { load: "not-found".into(), active: "inactive".into(), ..UnitState::default() }))
            .collect())
    }
}

/// Whether a service runs, as the launcher and `gizlet service` show it.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum State {
    Running,
    Starting,
    Stopping,
    Stopped,
    /// It exited and systemd starts it again shortly; with systemd's reason.
    Restarting(String),
    /// It failed and is not restarted; with systemd's reason.
    Failed(String),
}

impl State {
    fn of(unit: &UnitState) -> State {
        match (unit.active.as_str(), unit.sub.as_str()) {
            ("active" | "reloading", _) => State::Running,
            ("activating", "auto-restart") => State::Restarting(unit.result.clone()),
            ("activating", _) => State::Starting,
            ("deactivating", _) => State::Stopping,
            ("failed", _) => State::Failed(unit.result.clone()),
            _ => State::Stopped,
        }
    }

    /// Started or about to be, so stopping is what a switch does: what a Running switch shows.
    pub fn on(&self) -> bool {
        matches!(self, State::Running | State::Starting | State::Restarting(_))
    }

    pub fn word(&self) -> String {
        match self {
            State::Running => "running".into(),
            State::Starting => "starting".into(),
            State::Stopping => "stopping".into(),
            State::Stopped => "stopped".into(),
            State::Restarting(why) => format!("restarting ({why})"),
            State::Failed(why) => format!("failed ({why})"),
        }
    }
}

/// An installed service and how it runs.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Service {
    pub package: App,
    /// It starts at boot.
    pub boot: bool,
    pub state: State,
    pub pid: Option<u32>,
}

impl Service {
    pub fn id(&self) -> &str {
        self.package.id()
    }
}

/// The service manager of this system.
pub fn system_manager() -> Box<dyn Manager> {
    Box::new(Systemd::new())
}

/// One systemd `BindReadOnlyPaths=` directive for a service's bound local asset slot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceBindMount {
    pub source: PathBuf,
    pub target: PathBuf,
    /// Optional slots prefix `BindReadOnlyPaths=` with `-` so an unplugged volume on
    /// auto-restart does not fail the service unit.
    pub optional: bool,
}

/// Privileged local-asset mount directives that systemd applies BEFORE dropping
/// `CapabilityBoundingSet` (so the service daemon never needs `CAP_SYS_ADMIN`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServiceAssetMounts {
    pub bind_ro: Vec<ServiceBindMount>,
    /// True when the service declares or binds any local asset slot requiring pre-start preparation.
    pub has_local_assets: bool,
    /// True when the service uses a `mount == ""` local dir slot requiring `/run/gizlet-app-view/<id>`.
    pub has_root_overlay: bool,
}

fn escape_systemd_bind_path(path: &Path) -> Result<(String, bool), String> {
    let text = path
        .to_str()
        .ok_or_else(|| format!("non-UTF-8 mount path {} cannot be written into a unit", path.display()))?;
    if !text.starts_with('/') {
        return Err(format!("relative mount path {text:?} cannot be written into a unit"));
    }
    if text.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(format!("control characters in mount path {text:?} cannot be written into a unit"));
    }
    let mut escaped = String::with_capacity(text.len());
    let mut needs_quote = false;
    for ch in text.chars() {
        match ch {
            // Systemd expands `%` specifiers (`%v`, `%h`, `%i`, ...) even inside double quotes.
            '%' => {
                escaped.push_str("%%");
            }
            '\\' => {
                escaped.push_str("\\\\");
                needs_quote = true;
            }
            ':' => {
                escaped.push_str("\\:");
                needs_quote = true;
            }
            '"' => {
                escaped.push_str("\\\"");
                needs_quote = true;
            }
            c if c.is_whitespace() || c == '\'' => {
                escaped.push(c);
                needs_quote = true;
            }
            c => escaped.push(c),
        }
    }
    Ok((escaped, needs_quote))
}

fn format_bind_ro_spec(bind: &ServiceBindMount) -> Result<String, String> {
    let (src, q1) = escape_systemd_bind_path(&bind.source)?;
    let (dst, q2) = escape_systemd_bind_path(&bind.target)?;
    let prefix = if bind.optional { "-" } else { "" };
    if q1 || q2 {
        Ok(format!("\"{prefix}{src}:{dst}\""))
    } else {
        Ok(format!("{prefix}{src}:{dst}"))
    }
}

/// The unit of the service `id`, which `cli` runs from the data root
/// `prefix`. `device`: Gizlet OS, where a service needs the data partition
/// and runs as its own user. The unit has no `User=`: systemd resolves it
/// through NSS, and the read-only base names no app or service user, so
/// `gizlet service exec` starts as root and drops to the service's user
/// itself ([`gizlet_base::users::Credentials::drop_now`]). Its bounding set
/// holds the `capabilities` it declares that a service may have, and what
/// that drop needs; it has no ambient capabilities until the drop.
pub fn unit_file(id: &str, cli: &str, prefix: &str, device: bool, capabilities: &[String]) -> String {
    unit_file_with_assets(id, cli, prefix, device, capabilities, &ServiceAssetMounts::default())
        .expect("empty service asset mounts cannot fail")
}

/// Like [`unit_file`], also emitting systemd-managed read-only bind mounts
/// (`BindReadOnlyPaths=`) and privileged pre-start/post-stop helpers
/// (`ExecStartPre=+` / `ExecStopPost=+`) when the service uses local assets.
///
/// `CapabilityBoundingSet=` strictly excludes `CAP_SYS_ADMIN`: systemd executes
/// `BindReadOnlyPaths=` as PID 1 before dropping the bounding set, and `+`
/// lifecycle helpers run with full privileges outside the daemon boundary.
pub fn unit_file_with_assets(
    id: &str,
    cli: &str,
    prefix: &str,
    device: bool,
    capabilities: &[String],
    assets: &ServiceAssetMounts,
) -> Result<String, String> {
    let runtime = RUN_DIR.trim_start_matches("/run/");
    // On Gizlet OS a service needs the data partition, and stops before it at shutdown.
    let data = if device { "Requires=gizlet-data.service\nConditionPathExists=/run/gizlet-data.ready\n" } else { "" };
    let bounding = if device {
        let mut allowed: Vec<&str> = capabilities.iter().map(String::as_str).filter(|c| apps::CAPABILITIES.contains(c)).collect();
        allowed.sort_unstable();
        allowed.dedup();
        allowed.extend(gizlet_base::users::SERVICE_EXEC_CAPABILITIES);
        format!("CapabilityBoundingSet={}\n", allowed.join(" "))
    } else {
        String::new()
    };
    let mut pre_post = String::new();
    if assets.has_local_assets || assets.has_root_overlay || !assets.bind_ro.is_empty() {
        pre_post.push_str(&format!("ExecStartPre=+{cli} service prepare-assets {id}\n"));
    }
    let mut stop_post = String::new();
    if assets.has_root_overlay {
        stop_post.push_str(&format!("ExecStopPost=+{cli} service cleanup-assets {id}\n"));
    }
    let mut bind_lines = String::new();
    for bind in &assets.bind_ro {
        bind_lines.push_str(&format!("BindReadOnlyPaths={}\n", format_bind_ro_spec(bind)?));
    }
    Ok(format!(
        "# Written by gizlet for the service {id}; `gizlet uninstall {id}` removes it.\n\
         [Unit]\n\
         Description=Gizlet service {id}\n\
         After=gizlet-data.service network.target\n\
         {data}\
         StartLimitIntervalSec=60\n\
         StartLimitBurst=5\n\
         \n\
         [Service]\n\
         Type=exec\n\
         {pre_post}\
         ExecStart={cli} service exec {id}\n\
         {stop_post}\
         Environment=GIZLET_PREFIX={prefix}\n\
         {bounding}\
         {bind_lines}\
         Restart=on-failure\n\
         RestartSec=2\n\
         TimeoutStopSec=15\n\
         KillMode=control-group\n\
         RuntimeDirectory={runtime}/{id}\n\
         RuntimeDirectoryMode=0700\n\
         PrivateTmp=yes\n\
         StandardInput=null\n\
         StandardOutput=journal\n\
         StandardError=journal\n\
         SyslogIdentifier={id}\n"
    ))
}

/// Prepares a switch to the profile `key` names, once every service of the current one has exited
/// ([`Profiles::prepare_switch`]).
pub fn prepare_switch(library: &Library, profiles: &Profiles, key: &str, pin: Option<&str>) -> Result<Profile, String> {
    profiles.prepare_switch(key, pin, || library.stop_services())
}

impl Library {
    pub fn services_dir(&self) -> PathBuf {
        self.device_dir().join("packages/services")
    }

    /// The service's state and configuration in the current profile, kept across updates and uninstalls.
    pub fn service_data(&self, id: &str) -> PathBuf {
        self.profile().join("services").join(id)
    }

    /// The service's runtime folder, which systemd creates as it starts and removes once it stops.
    pub fn service_runtime(&self, id: &str) -> PathBuf {
        self.run_dir().join(id)
    }

    fn enabled_path(&self) -> PathBuf {
        self.profile().join("enabled-services")
    }

    /// The services the current profile starts at boot.
    pub fn enabled(&self) -> BTreeSet<String> {
        fs::read_to_string(self.enabled_path())
            .unwrap_or_default()
            .lines()
            .map(str::trim)
            .filter(|id| gizlet_base::names::is_valid_id(id))
            .map(String::from)
            .collect()
    }

    /// Adds `id` to the current profile's services started at boot, or takes it out.
    fn set_enabled(&self, id: &str, on: bool) -> Result<(), String> {
        let mut enabled = self.enabled();
        let changed = if on { enabled.insert(id.to_string()) } else { enabled.remove(id) };
        if !changed {
            return Ok(());
        }
        let path = self.enabled_path();
        let text: String = enabled.iter().map(|id| format!("{id}\n")).collect();
        gizlet_base::write_atomic(&path, text.as_bytes()).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(())
    }

    /// The package of a service being uninstalled: renamed here once it is
    /// stopped and unregistered, it marks the uninstall until it is finished.
    pub(crate) fn uninstalling(&self, id: &str) -> PathBuf {
        self.services_dir().join(format!(".uninstall-{id}"))
    }

    /// Present from before a new service takes its place until it has
    /// started: one left behind marks an install that was never confirmed.
    pub(crate) fn unconfirmed(&self, id: &str) -> PathBuf {
        self.services_dir().join(format!(".new-{id}"))
    }

    /// Present while an update replaces a service that was running: in
    /// `/run`, so it says so only until the next boot.
    fn restart_flag(&self, id: &str) -> PathBuf {
        self.run_dir().join(format!(".restart-{id}"))
    }

    /// Computes systemd-managed read-only bind mounts and lifecycle hooks for an installed service.
    pub fn service_asset_mounts(&self, package: &App) -> Result<ServiceAssetMounts, String> {
        let mut out = ServiceAssetMounts::default();
        if package.manifest.assets.is_empty() {
            return Ok(out);
        }
        let mounted = crate::local_assets::MountedVolumes::detect();
        let bindings = crate::local_assets::load_bindings(self.prefix());
        let app_bindings = bindings.apps.get(package.id());
        let slots = crate::local_assets::resolve_app_slots(self, package, &mounted);

        for asset in &package.manifest.assets {
            if asset.is_local_capable() {
                out.has_local_assets = true;
                if asset.mount.is_empty() {
                    out.has_root_overlay = true;
                }
            }
        }

        for slot in slots {
            match slot.status {
                crate::local_assets::SlotStatus::Bound { path, zip_entry, .. } => {
                    out.has_local_assets = true;
                    if slot.mount.is_empty() {
                        out.has_root_overlay = true;
                        continue;
                    }
                    let raw_src = PathBuf::from(&path);
                    let source = if let Some(entry_name) = zip_entry.as_deref() {
                        crate::local_assets::validate_mount_source(&raw_src, apps::AssetKind::File)?;
                        let b64 = app_bindings
                            .and_then(|s| s.get(&slot.name))
                            .and_then(|b| b.zip_entry_b64.as_deref());
                        crate::local_assets::rom_cache_entry_path(
                            self,
                            package.id(),
                            &slot.name,
                            &raw_src,
                            entry_name,
                            b64,
                        )?
                        .0
                    } else {
                        crate::local_assets::validate_mount_source(&raw_src, slot.kind)?;
                        raw_src
                    };
                    out.bind_ro.push(ServiceBindMount {
                        source,
                        target: package.dir.join(&slot.mount),
                        optional: !slot.required,
                    });
                }
                crate::local_assets::SlotStatus::Offline { .. } => {
                    out.has_local_assets = true;
                    if slot.mount.is_empty() {
                        out.has_root_overlay = true;
                    }
                }
                crate::local_assets::SlotStatus::Hosted { .. }
                | crate::local_assets::SlotStatus::Missing
                | crate::local_assets::SlotStatus::OptionalUninstalled => {}
            }
        }
        Ok(out)
    }

    /// The unit that runs the service: on Gizlet OS as its own user (see
    /// [`unit_file_with_assets`]), with the capabilities it declares and no others.
    pub fn unit_text(&self, id: &str) -> Result<String, String> {
        let cli = gizlet_base::units::cli_path()?;
        let cli = gizlet_base::units::safe_path(&cli).ok_or_else(|| format!("{} cannot be written into a unit", cli.display()))?;
        let prefix = self.prefix();
        let prefix = gizlet_base::units::safe_path(prefix).ok_or_else(|| format!("{} cannot be written into a unit", prefix.display()))?;
        // Before the service could run: an ID keeps its user for good.
        if gizlet_base::users::enforced() {
            self.package_uid(id)?;
        }
        let package = self.find_service(id).ok();
        let capabilities = package.as_ref().map(|p| p.manifest.capabilities.clone()).unwrap_or_default();
        let assets = match package.as_ref() {
            Some(pkg) => self.service_asset_mounts(pkg)?,
            None => ServiceAssetMounts::default(),
        };
        unit_file_with_assets(id, cli, prefix, cfg!(feature = "gizlet-os"), &capabilities, &assets)
    }

    /// Re-writes an installed service's systemd unit if the service manager is available and
    /// this library owns the unit (called after local asset bindings change).
    pub(crate) fn refresh_service_unit_if_available(&self, id: &str) {
        if self.find_service(id).is_err() {
            return;
        }
        if self.manager().available().is_err() {
            return;
        }
        if self.manager().read_unit(&unit_name(id)).is_none() {
            return;
        }
        let _ = self.register(id);
    }

    /// The prefix a written unit runs its service from.
    fn unit_prefix(text: &str) -> Option<&str> {
        text.lines().find_map(|line| line.strip_prefix("Environment=GIZLET_PREFIX="))
    }

    /// Whether this library may change `unit`: it is not written, or written for this prefix.
    fn owns(&self, unit: &str) -> Result<(), String> {
        let Some(text) = self.manager().read_unit(unit) else { return Ok(()) };
        match Self::unit_prefix(&text) {
            Some(prefix) if Path::new(prefix) == self.prefix() => Ok(()),
            other => Err(format!("{unit} runs a service installed in {}, not in {}; it is left alone", other.unwrap_or("another place"), self.prefix().display())),
        }
    }

    /// The service `id` as installed, without the lock.
    pub fn find_service(&self, id: &str) -> Result<App, String> {
        if !gizlet_base::names::is_valid_id(id) {
            return Err(format!("{id:?} is not a service ID"));
        }
        let dir = self.services_dir().join(id);
        if !dir.is_dir() {
            return Err(if self.apps_dir().join(id).is_dir() {
                format!("{id} is an app, not a service")
            } else {
                format!("{id} is not installed")
            });
        }
        let package = self.load(&dir)?;
        if package.manifest.kind() != Kind::Service {
            return Err(format!("{} holds {id}, which is not a service", dir.display()));
        }
        Ok(package)
    }

    /// Installed service packages, by ID.
    pub(crate) fn service_packages(&self) -> Vec<App> {
        let mut found: Vec<App> = fs::read_dir(self.services_dir())
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
            .filter_map(|e| self.find_service(&e.file_name().to_string_lossy()).ok())
            .collect();
        found.sort_by(|a, b| a.id().cmp(b.id()));
        found
    }

    fn unit_state(&self, id: &str) -> Result<UnitState, String> {
        let mut states = self.manager().states(&[unit_name(id)])?;
        Ok(states.pop().unwrap_or_default())
    }

    fn status_with_enabled(package: App, unit: &UnitState, enabled: &BTreeSet<String>) -> Service {
        let boot = enabled.contains(package.id());
        Service { boot, state: State::of(unit), pid: (unit.pid != 0).then_some(unit.pid), package }
    }

    fn status(&self, package: App, unit: &UnitState) -> Service {
        Self::status_with_enabled(package, unit, &self.enabled())
    }

    /// The installed services and how each runs. Like the shelf's scan, it
    /// first finishes an interrupted update or uninstall if nothing else holds
    /// the library.
    pub fn services(&self) -> Result<Vec<Service>, String> {
        self.recover_if_free();
        let packages = self.service_packages();
        if packages.is_empty() {
            return Ok(Vec::new());
        }
        self.manager().available()?;
        let units: Vec<String> = packages.iter().map(|p| unit_name(p.id())).collect();
        let states = self.manager().states(&units)?;
        let enabled = self.enabled();
        Ok(packages.into_iter().zip(states.iter()).map(|(p, s)| Self::status_with_enabled(p, s, &enabled)).collect())
    }

    pub fn service(&self, id: &str) -> Result<Service, String> {
        self.recover_if_free();
        let package = self.find_service(id)?;
        self.manager().available()?;
        let unit = self.unit_state(id)?;
        Ok(self.status(package, &unit))
    }

    /// Writes the service's unit and has the manager read it if it changed.
    fn register(&self, id: &str) -> Result<(), String> {
        self.owns(&unit_name(id))?;
        let text = self.unit_text(id)?;
        if self.manager().write_unit(&unit_name(id), Some(&text)).map_err(|e| format!("cannot register {id}: {e}"))? {
            self.manager().reload().map_err(|e| format!("cannot register {id}: {e}"))?;
        }
        Ok(())
    }

    /// Starts the service and waits until it has kept running for a moment.
    /// A start asked for is never refused for earlier failures: their count
    /// limits automatic restarts only.
    fn start_checked(&self, id: &str) -> Result<(), String> {
        let unit = unit_name(id);
        self.manager().reset_failed(&unit);
        self.manager().start(&unit, true)?;
        let deadline = Instant::now() + self.manager().probation();
        loop {
            let state = self.unit_state(id)?;
            if let Some(problem) = state.start_problem() {
                return Err(problem);
            }
            if Instant::now() >= deadline {
                // Started means running now, not still on its way.
                return match state.active.as_str() {
                    "active" | "reloading" => Ok(()),
                    other => Err(format!("it is still {other} ({})", state.sub)),
                };
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// Stops the service and every process it started, then holds its
    /// running lock: nothing of it runs until the lock is dropped.
    fn stop_verified(&self, id: &str) -> Result<gizlet_base::FileLock, String> {
        let unit = unit_name(id);
        if let Err(e) = self.manager().available() {
            // Without a manager nothing was started for it, except perhaps by hand.
            return self.not_running_settled(id).map_err(|_| format!("{id} is running ({e})"));
        }
        self.owns(&unit)?;
        let before = self.unit_state(id)?;
        if before.load != "not-found" || before.running() {
            self.manager().stop(&unit)?;
        }
        let after = self.unit_state(id)?;
        if after.running() {
            let left = if after.cgroup.is_empty() { String::new() } else { format!(", processes remain in {}", after.cgroup) };
            return Err(format!("{unit} is still {} ({}){left}", after.active, after.sub));
        }
        self.not_running_settled(id).map_err(|_| format!("{id} is still running outside {unit}, as `gizlet service exec {id}`"))
    }

    /// The service's running lock, held exclusively. A process another thread
    /// is starting holds a copy of every open descriptor until it runs its
    /// program, so a lock that seems held is tried again for a moment.
    fn not_running_settled(&self, id: &str) -> Result<gizlet_base::FileLock, String> {
        let root = self.services_dir();
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            match self.not_running(&root, id) {
                Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
                result => return result,
            }
        }
    }

    /// Installs or updates the service unpacked in `staging`, with the
    /// library locked. A new service starts and starts at boot. An update
    /// stops the running version first, keeps the state and the boot choice,
    /// and starts the new version if the old one was running; if it fails to
    /// start, the previous version comes back.
    pub(crate) fn install_service(&self, manifest: &Manifest, staging: &Path) -> Result<App, String> {
        let id = manifest.id.as_str();
        settings_program(manifest, staging)?;
        if self.find_app_entry_in(&self.apps_dir(), id).is_some() {
            return Err(format!("{id} is installed as an app; uninstall it first"));
        }
        if self.runtimes_dir().join(id).exists() {
            return Err(format!("{id} is installed as a runtime; uninstall it first"));
        }
        if self.uninstalling(id).exists() {
            return Err(format!("an earlier uninstall of {id} did not finish; run `gizlet uninstall {id}` first"));
        }
        self.manager().available().map_err(|e| format!("cannot install the service {id}: {e}"))?;
        let root = self.services_dir();
        self.package_folder(&root).map_err(|e| format!("{}: {e}", root.display()))?;
        let dest = root.join(id);
        let old = self.backup_in(&root, id);
        let previous = match dest.exists() {
            true => Some(self.find_service(id).map_err(|e| format!("the installed {id} is damaged ({e}); run `gizlet uninstall {id}` first"))?),
            false => None,
        };
        // Its settings must not be open on the version this replaces.
        let settings = self.settings_closed(id).map_err(|e| format!("{e}; the installed version is unchanged"))?;
        let was_running = previous.is_some() && self.unit_state(id)?.running();
        // If this update is cut short, recovery in this boot starts the previous version again.
        let _restart = if was_running { Some(Flag::write(self.restart_flag(id))?) } else { None };
        let running = self.stop_verified(id).map_err(|e| format!("cannot stop {id} to update it: {e}; the installed version is unchanged"))?;
        if previous.is_none() {
            let marker = self.unconfirmed(id);
            fs::write(&marker, "").map_err(|e| format!("{}: {e}", marker.display()))?;
            let _ = gizlet_base::sync_file(&marker);
            let _ = gizlet_base::sync_dir(&root);
        }
        let swapped = (|| {
            if previous.is_some() {
                fs::rename(&dest, &old).map_err(|e| format!("{}: {e}", dest.display()))?;
            }
            if let Err(e) = fs::rename(staging, &dest) {
                if previous.is_some() {
                    let _ = fs::rename(&old, &dest);
                }
                return Err(format!("{}: {e}", dest.display()));
            }
            Ok(())
        })();
        drop(running);
        if let Err(e) = swapped {
            if previous.is_none() {
                let _ = fs::remove_file(self.unconfirmed(id));
            }
            if !was_running {
                return Err(e);
            }
            if !dest.is_dir() {
                // Recovery puts the installed version back and, from this flag, starts it.
                std::mem::forget(_restart);
                return Err(format!("{e}; the next `gizlet` command puts the installed version back and starts it"));
            }
            return Err(match self.start_checked(id) {
                Ok(()) => format!("{e}; the installed version is unchanged and running again"),
                Err(again) => format!("{e}; the installed version is unchanged but did not start again: {again}"),
            });
        }
        let _ = gizlet_base::sync_dir(&root);
        // Resolve cached local-asset bindings (`asset-index.json`, zero disk scan) BEFORE
        // writing the systemd unit or attempting the first start so `BindReadOnlyPaths=` and
        // `ExecStartPre=+prepare-assets` see them immediately.
        let installed_pkg = self.load(&dest);
        let awaiting_local_assets = if let Ok(ref pkg) = installed_pkg {
            if manifest.schema() >= 5 && !manifest.assets.is_empty() {
                let mounted = crate::local_assets::MountedVolumes::detect();
                let _ = crate::local_assets::bind_installed_app_from_cache(self.prefix(), manifest, &mounted);
                matches!(
                    crate::local_assets::check_launch_readiness(self, pkg, &mounted),
                    Err(
                        crate::local_assets::LaunchAssetError::MissingRequired { .. }
                            | crate::local_assets::LaunchAssetError::VolumeOffline { .. }
                    )
                )
            } else {
                false
            }
        } else {
            false
        };
        let started = self.register(id).and_then(|()| {
            if awaiting_local_assets {
                // Required local asset slots still need manual binding (or TF2 insertion):
                // keep the service cleanly installed and registered in a stopped state instead
                // of failing startup and rolling back the installation.
                return Ok(());
            }
            if previous.is_none() {
                self.set_enabled(id, true)?;
            }
            if previous.is_none() || was_running {
                self.start_checked(id)?;
            }
            Ok(())
        });
        // Committing renames the backup away in one step before deleting it,
        // so recovery never puts back a half-deleted one. An update that
        // cannot be committed is undone now, as recovery would undo it.
        let trash = root.join(format!(".remove-{id}-{}-old", std::process::id()));
        let started_ok = started.is_ok();
        let committed = started.and_then(|()| match previous {
            Some(_) => fs::rename(&old, &trash).map_err(|e| format!("{}: {e}", old.display())),
            None => Ok(()),
        });
        let Err(problem) = committed else {
            if previous.is_some() {
                let _ = gizlet_base::sync_dir(&root);
                let _ = fs::remove_dir_all(&trash);
                let _ = gizlet_base::sync_dir(&root);
            } else {
                let _ = fs::remove_file(self.unconfirmed(id));
                let _ = gizlet_base::sync_dir(&root);
            }
            return self.load(&dest);
        };
        let logs = format!("see `journalctl -u {}`", unit_name(id));
        let Some(previous) = previous else {
            // The marker stays until it is removed, so recovery finishes what this cannot.
            let removed = self.remove_service(id, Some(settings));
            if removed.is_ok() {
                let _ = fs::remove_file(self.unconfirmed(id));
            }
            return Err(match removed {
                Ok(()) => format!("{id} did not start: {problem}; it was not installed ({logs})"),
                Err(e) => format!("{id} did not start: {problem} ({logs}); removing it again failed: {e}"),
            });
        };
        // Put the previous version back as it was.
        let version = &previous.manifest.version;
        let failed = if started_ok { "started, but its update cannot be confirmed" } else { "did not start" };
        let restored = self.stop_verified(id).and_then(|running| {
            let trash = root.join(format!(".remove-{id}-{}-new", std::process::id()));
            fs::rename(&dest, &trash).map_err(|e| format!("{}: {e}", dest.display()))?;
            fs::rename(&old, &dest).map_err(|e| format!("{}: {e}", old.display()))?;
            let _ = gizlet_base::sync_dir(&root);
            let _ = fs::remove_dir_all(&trash);
            drop(running);
            self.register(id)?;
            if was_running {
                self.start_checked(id)?;
            }
            Ok(())
        });
        if restored.is_err() && was_running {
            // Recovery finishes the rollback later, and from this flag starts the previous version.
            std::mem::forget(_restart);
        }
        Err(match restored {
            Ok(()) if was_running => format!("{id} {} {failed}: {problem} ({logs}); {version} is back and running", manifest.version),
            Ok(()) => format!("{id} {} {failed}: {problem} ({logs}); {version} is back", manifest.version),
            Err(e) => format!("{id} {} {failed}: {problem} ({logs}); restoring {version} failed: {e}", manifest.version),
        })
    }

    /// Uninstalls the service with the library locked: the current profile
    /// no longer starts it at boot, it and every process it started stop, its
    /// unit is unregistered, and its package and runtime folder are deleted.
    /// Each profile's state stays. Each failure says what is left and what to do.
    /// `settings` is the service's settings lock if the caller holds it.
    pub(crate) fn remove_service(&self, id: &str, settings: Option<gizlet_base::FileLock>) -> Result<(), String> {
        let root = self.services_dir();
        let unit = unit_name(id);
        let again = format!("then run `gizlet uninstall {id}` again");
        let settings = match settings {
            Some(held) => held,
            None => self.settings_closed(id).map_err(|e| format!("{e}; nothing was removed"))?,
        };
        self.set_enabled(id, false).map_err(|e| format!("cannot turn off {id} at boot: {e}; nothing was removed"))?;
        let running = self.stop_verified(id).map_err(|e| {
            format!("cannot stop {id}: {e}. Nothing was removed, and it no longer starts at boot: restart the device, {again}")
        })?;
        if self.manager().available().is_ok() {
            let removed = self.manager().write_unit(&unit, None).map_err(|e| format!("cannot unregister {unit}: {e}; {again}"))?;
            if removed {
                self.manager().reload().map_err(|e| format!("cannot unregister {unit}: {e}; {again}"))?;
            }
            self.manager().reset_failed(&unit);
        }
        // From here it is no longer installed, and the renamed package marks
        // the uninstall until everything is deleted, even across a power loss.
        let dir = root.join(id);
        fs::rename(&dir, self.uninstalling(id)).map_err(|e| format!("{id} is stopped and unregistered, but {}: {e}; {again}", dir.display()))?;
        let _ = gizlet_base::sync_dir(&root);
        self.finish_uninstall(id, Some(running))?;
        // Removed while held: a settings run waiting on it finds the service gone.
        let _ = fs::remove_file(self.settings_lock(id));
        drop(settings);
        Ok(())
    }

    /// Deletes what an uninstall leaves once the service is stopped and
    /// unregistered: its runtime folder and lock, then its package. The
    /// profiles' state stays. `running` is its running lock if the caller holds it.
    pub(crate) fn finish_uninstall(&self, id: &str, running: Option<gizlet_base::FileLock>) -> Result<(), String> {
        let again = format!("then run `gizlet uninstall {id}` again");
        let root = self.services_dir();
        let running = match running {
            Some(lock) => lock,
            None => self.not_running_settled(id).map_err(|_| format!("{id} is still running, as `gizlet service exec {id}`; stop it, {again}"))?,
        };
        // The runtime folder is shared by name; another prefix may run its own service of this ID by now.
        if self.owns(&unit_name(id)).is_ok() {
            let dir = self.service_runtime(id);
            remove_tree(&dir).map_err(|e| format!("{id} is stopped and unregistered, but {} cannot be deleted: {e}; {again}", dir.display()))?;
        }
        drop(running);
        let _ = fs::remove_file(self.running_in(&root, id));
        let package = self.uninstalling(id);
        remove_tree(&package).map_err(|e| format!("{id} is stopped and unregistered, but {} cannot be deleted: {e}; {again}", package.display()))?;
        let _ = gizlet_base::sync_dir(&root);
        let _ = crate::local_assets::remove_installed_rules_for_package(self.prefix(), id);
        Ok(())
    }

    /// After a crash in the middle of an update, with the library locked: a
    /// backup is deleted only once the new version has started, so one left
    /// beside an installed version means that version was never confirmed.
    /// It is stopped and the backup goes back in place; boot then starts it
    /// as before. Until the service can be stopped, both are left as they are.
    pub(crate) fn restore_service(&self, id: &str, backup: &Path) {
        let root = self.services_dir();
        let dest = root.join(id);
        // Not while the version in place has its settings open; recovery tries again later.
        let Ok(_settings) = self.settings_closed(id) else { return };
        if dest.exists() {
            let Ok(running) = self.stop_verified(id) else { return };
            let trash = root.join(format!(".remove-{id}-{}", std::process::id()));
            if fs::rename(&dest, &trash).is_err() {
                return;
            }
            let _ = fs::rename(backup, &dest);
            let _ = gizlet_base::sync_dir(&root);
            let _ = fs::remove_dir_all(&trash);
            drop(running);
        } else if fs::rename(backup, &dest).is_ok() {
            let _ = gizlet_base::sync_dir(&root);
        }
        // The update was cut short in this boot: the previous version ran, so it runs again.
        let flag = self.restart_flag(id);
        if flag.exists() && dest.is_dir() && self.register(id).is_ok() {
            let _ = self.manager().start(&unit_name(id), false);
        }
        let _ = fs::remove_file(flag);
        if let Ok(app) = self.find_service(id) {
            let repo = crate::store::Store::new(self)
                .origin(id)
                .map(|o| o.repo)
                .unwrap_or_default();
            let _ = crate::local_assets::upsert_installed_rules_for_package(self, &app.manifest, &repo);
        }
    }

    /// After a crash in the middle of a first install, with the library
    /// locked: a new service that was never confirmed to start is removed
    /// again, before anything could start it at boot.
    pub(crate) fn drop_unconfirmed(&self, id: &str) {
        if self.services_dir().join(id).is_dir() && self.remove_service(id, None).is_err() {
            return;
        }
        let _ = fs::remove_file(self.unconfirmed(id));
        let _ = gizlet_base::sync_dir(&self.services_dir());
    }

    /// After a crash in the middle of an uninstall, with the library locked:
    /// deletes the running locks of services that are no longer installed.
    pub(crate) fn sweep_services(&self) {
        let root = self.services_dir();
        // A backup that recovery could not yet put back still holds the service.
        let installed = |id: &str| root.join(id).exists() || self.backup_in(&root, id).exists();
        // An update cut short before its backup was made stopped a running
        // service that is still installed as it was: it runs again.
        for e in fs::read_dir(self.run_dir()).into_iter().flatten().flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let Some(id) = name.strip_prefix(".restart-").filter(|id| gizlet_base::names::is_valid_id(id)) else { continue };
            if !root.join(id).is_dir() || self.backup_in(&root, id).exists() || self.owns(&unit_name(id)).is_err() {
                continue;
            }
            if self.register(id).is_ok() {
                let _ = self.manager().start(&unit_name(id), false);
            }
            let _ = fs::remove_file(e.path());
        }
        for e in fs::read_dir(&root).into_iter().flatten().flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let lock = if let Some(id) = name.strip_prefix(".running-").filter(|id| !installed(id)) {
                self.not_running(&root, id)
            } else if let Some(id) = name.strip_prefix(".settings-").filter(|id| !installed(id)) {
                self.settings_closed(id)
            } else {
                continue;
            };
            if let Ok(lock) = lock {
                let _ = fs::remove_file(e.path());
                drop(lock);
            }
        }
        // Runtime folders are left alone: systemd removes each as its service
        // stops, /run is empty after a power loss, and another prefix's
        // services may share the folder.
    }

    /// Starts the service, registering its unit first if needed.
    pub fn start_service(&self, id: &str) -> Result<Service, String> {
        let _lock = self.lock_waiting()?;
        self.recover();
        self.find_service(id)?;
        self.manager().available()?;
        self.register(id)?;
        self.start_checked(id).map_err(|e| format!("{id} did not start: {e} (see `journalctl -u {}`)", unit_name(id)))?;
        self.service(id)
    }

    /// Stops the service and every process it started.
    pub fn stop_service(&self, id: &str) -> Result<Service, String> {
        let _lock = self.lock_waiting()?;
        self.recover();
        self.find_service(id)?;
        self.manager().available()?;
        self.stop_verified(id).map_err(|e| format!("cannot stop {id}: {e}"))?;
        self.service(id)
    }

    pub fn restart_service(&self, id: &str) -> Result<Service, String> {
        self.stop_service(id)?;
        self.start_service(id)
    }

    /// Chooses whether the current profile starts the service at boot; it does not start or stop it now.
    pub fn set_service_boot(&self, id: &str, on: bool) -> Result<Service, String> {
        let _lock = self.lock_waiting()?;
        self.recover();
        self.find_service(id)?;
        self.set_enabled(id, on)?;
        self.service(id)
    }

    /// Stops every running service and waits until each has exited, as a
    /// switch to another profile does before the restart. Returns the
    /// services stopped; any that cannot be stopped make it fail.
    pub fn stop_services(&self) -> Result<Vec<String>, String> {
        let _lock = self.lock_waiting()?;
        self.recover();
        let packages = self.service_packages();
        if packages.is_empty() {
            return Ok(Vec::new());
        }
        self.manager().available()?;
        let mut stopped = Vec::new();
        let mut errors = Vec::new();
        for package in &packages {
            let id = package.id();
            match self.unit_state(id) {
                Ok(state) if !state.running() => {}
                Ok(_) => match self.stop_verified(id) {
                    Ok(_running) => stopped.push(id.to_string()),
                    Err(e) => errors.push(format!("cannot stop {id}: {e}")),
                },
                Err(e) => errors.push(format!("cannot read the state of {id}: {e}")),
            }
        }
        if errors.is_empty() {
            Ok(stopped)
        } else {
            Err(errors.join("; "))
        }
    }

    /// At boot: registers every installed service, unregisters units of
    /// services no longer installed, and starts those set to start at boot
    /// without waiting for them. Returns the services started.
    pub fn boot_services(&self) -> Result<Vec<String>, String> {
        let _lock = self.lock_waiting()?;
        self.recover();
        let packages = self.service_packages();
        let stale: Vec<String> = self
            .manager()
            .units()
            .into_iter()
            .filter(|u| !packages.iter().any(|p| unit_name(p.id()) == *u) && self.owns(u).is_ok())
            .collect();
        if packages.is_empty() && stale.is_empty() {
            return Ok(Vec::new());
        }
        self.manager().available()?;
        let mut changed = false;
        let mut errors = Vec::new();
        let mut registered = Vec::new();
        for package in &packages {
            let unit = unit_name(package.id());
            match self.owns(&unit).and_then(|()| self.unit_text(package.id())).and_then(|text| self.manager().write_unit(&unit, Some(&text))) {
                Ok(wrote) => {
                    changed |= wrote;
                    registered.push(package);
                }
                Err(e) => errors.push(format!("cannot register {}: {e}", package.id())),
            }
        }
        for unit in &stale {
            match self.manager().write_unit(unit, None) {
                Ok(removed) => changed |= removed,
                Err(e) => errors.push(format!("cannot unregister {unit}: {e}")),
            }
        }
        if changed {
            self.manager().reload()?;
        }
        let mut started = Vec::new();
        // Only units written for this prefix: another prefix's unit of the same ID is not ours to start.
        let enabled = self.enabled();
        for package in registered.into_iter().filter(|p| enabled.contains(p.id())) {
            match self.manager().start(&unit_name(package.id()), false) {
                Ok(()) => started.push(package.id().to_string()),
                Err(e) => errors.push(format!("cannot start {}: {e}", package.id())),
            }
        }
        if errors.is_empty() {
            Ok(started)
        } else {
            Err(errors.join("\n"))
        }
    }

    /// Privileged pre-start helper (`ExecStartPre=+gizlet service prepare-assets ID`):
    /// runs outside the service daemon's `CapabilityBoundingSet` to verify required local slots,
    /// populate `.zip` ROM caches under `device/rom-cache/<id>/`, pre-create bind target
    /// placeholders for systemd's `BindReadOnlyPaths=`, and mount any `mount == ""` read-only
    /// OverlayFS view at `/run/gizlet-app-view/<id>`.
    pub fn prepare_service_assets(&self, id: &str) -> Result<(), String> {
        if gizlet_base::users::enforced() && !gizlet_base::users::is_root() {
            return Err(format!("prepare-assets for {id} must run as root"));
        }
        let package = self.find_service(id)?;
        if package.manifest.assets.is_empty() {
            return Ok(());
        }
        let mounted = crate::local_assets::MountedVolumes::detect();
        let prepared = crate::local_assets::prepare_launch(self, &package, &mounted, false)
            .map_err(|e| format!("cannot prepare assets for {id}: {e}"))?;
        #[cfg(target_os = "linux")]
        if let Some(plan) = &prepared.mount_plan {
            crate::local_assets::prepare_service_mount_plan(plan)?;
        }
        #[cfg(not(target_os = "linux"))]
        let _ = prepared;
        Ok(())
    }

    /// Privileged post-stop helper (`ExecStopPost=+gizlet service cleanup-assets ID`):
    /// tears down `/run/gizlet-app-view/<id>` when a service used a `mount == ""` root overlay.
    pub fn cleanup_service_assets(&self, id: &str) -> Result<(), String> {
        if gizlet_base::users::enforced() && !gizlet_base::users::is_root() {
            return Err(format!("cleanup-assets for {id} must run as root"));
        }
        if !gizlet_base::names::is_valid_id(id) {
            return Err(format!("{id:?} is not a service ID"));
        }
        #[cfg(target_os = "linux")]
        {
            crate::local_assets::cleanup_service_overlay_view(id)?;
        }
        Ok(())
    }

    /// Runs the service in this process, as its unit does: prepares its
    /// state and runtime folders and replaces this process with its entry,
    /// which keeps the service's running lock. Returns only on failure.
    ///
    /// Local asset mounts are NEVER performed here: systemd applies `BindReadOnlyPaths=`
    /// as PID 1 and runs `ExecStartPre=+gizlet service prepare-assets` before entering
    /// the daemon's restricted `CapabilityBoundingSet` (which excludes `CAP_SYS_ADMIN`).
    pub fn exec_service(&self, id: &str) -> String {
        let root = self.services_dir();
        if let Err(e) = self.find_service(id) {
            return e;
        }
        // Held by the service and everything it starts: an update or
        // uninstall waits for all of them to stop.
        let running = match self.hold_running(&root, id) {
            Ok(file) => file,
            Err(e) => return format!("cannot mark {id} running: {e}"),
        };
        let package = match self.find_service(id) {
            Ok(package) => package,
            Err(e) => return e,
        };
        let runtime = std::env::var_os("RUNTIME_DIRECTORY").map(PathBuf::from).unwrap_or_else(|| self.service_runtime(id));
        if let Err(e) = private_dir(&runtime) {
            return format!("{}: {e}", runtime.display());
        }
        let entry = package.entry();
        let prepared_assets = if package.manifest.assets.is_empty() {
            crate::local_assets::PreparedLaunch::noop(&package.dir)
        } else {
            let mounted_volumes = crate::local_assets::MountedVolumes::detect();
            match crate::local_assets::prepare_launch(self, &package, &mounted_volumes, false) {
                Ok(p) => p,
                Err(e) => return format!("cannot start {id}: {e}"),
            }
        };
        let mut cmd = match self.service_command(&package, &entry, &runtime) {
            Ok(cmd) => cmd,
            Err(e) => return e,
        };
        apply_service_overlay_dir(&mut cmd, &package.dir, &prepared_assets.effective_app_dir, true);
        for (k, v) in &prepared_assets.envs {
            cmd.env(k, v);
        }
        // On Gizlet OS its unit starts this as root, bounded to the
        // capabilities it declares and those needed to become its user.
        if gizlet_base::users::enforced() {
            match self.service_user(&package, &runtime) {
                Ok(user) => {
                    self.daemon_env(&mut cmd, id);
                    user.apply(&mut cmd);
                }
                Err(e) => return format!("cannot start {id} as its own user: {e}"),
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            use std::os::unix::process::CommandExt;
            unsafe { libc::fcntl(running.as_raw_fd(), libc::F_SETFD, 0) };
            let err = cmd.exec();
            format!("cannot start {}: {err}", entry.display())
        }
        #[cfg(not(unix))]
        {
            drop(running);
            format!("cannot start {}: services need Unix", entry.display())
        }
    }
}

/// An empty file that exists until dropped, unless the process ends first.
struct Flag(PathBuf);

impl Flag {
    fn write(path: PathBuf) -> Result<Flag, String> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        fs::write(&path, "").map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Flag(path))
    }
}

impl Drop for Flag {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Deletes a folder and everything in it, if it exists.
fn remove_tree(dir: &Path) -> io::Result<()> {
    match fs::symlink_metadata(dir) {
        Ok(m) if m.is_dir() => fs::remove_dir_all(dir),
        Ok(_) => fs::remove_file(dir),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// The settings program of the service package in `dir`, or why it has none
/// and so cannot be installed or opened on this Gizlet OS: every service must
/// name a settings program in its manifest and ship it. A version made before
/// that rule needs an update.
pub fn settings_program(manifest: &Manifest, dir: &Path) -> Result<PathBuf, String> {
    let (id, version) = (&manifest.id, &manifest.version);
    let Some(settings) = &manifest.settings else {
        return Err(format!(
            "{id} {version} is not compatible with this Gizlet OS: a service must provide a settings program (`settings` in its gizlet.toml package); install a newer version of {id}"
        ));
    };
    let program = dir.join(settings);
    if !is_executable(&program) {
        return Err(format!("{id} {version} names the settings program {settings}, but the package has no such executable"));
    }
    Ok(program)
}

fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

/// Whether `file` is still the file at `path`.
fn same_file(file: &File, path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (file.metadata(), fs::metadata(path)) {
            (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (file, path);
        true
    }
}

impl Library {
    /// The lock a service's settings program holds shared while it runs.
    pub(crate) fn settings_lock(&self, id: &str) -> PathBuf {
        self.services_dir().join(format!(".settings-{id}"))
    }

    /// Holds the service's settings lock exclusively, or says its settings
    /// are open: an update or uninstall must not replace the program in use.
    pub(crate) fn settings_closed(&self, id: &str) -> Result<gizlet_base::FileLock, String> {
        let path = self.settings_lock(id);
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        apps::lock_exclusive(&path, || format!("the settings of {id} are open; close them first"))
    }

    /// The installed service and its settings lock, held shared until
    /// dropped, for running its settings program; it waits while an update
    /// holds the lock, and refuses a service without settings.
    pub fn open_settings(&self, id: &str) -> Result<(App, File), String> {
        self.open_settings_inner(id, true)
    }

    pub fn open_settings_recovered(&self, id: &str) -> Result<(App, File), String> {
        self.open_settings_inner(id, false)
    }

    fn open_settings_inner(&self, id: &str, recover: bool) -> Result<(App, File), String> {
        // An update cut short is finished first, so its settings never run unconfirmed
        // and a service it moved aside is found again.
        if recover {
            self.recover_if_free();
        }
        self.find_service(id)?;
        let path = self.settings_lock(id);
        let file = loop {
            let file = apps::lock_shared(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            // An uninstall removes the lock file while it holds it: a lock on that removed file protects nothing.
            if same_file(&file, &path) {
                break file;
            }
        };
        if self.backup_in(&self.services_dir(), id).exists() || self.unconfirmed(id).exists() {
            return Err(format!("{id} is being updated; try again once the update finishes"));
        }
        let package = self.find_service(id)?;
        settings_program(&package.manifest, &package.dir)?;
        Ok((package, file))
    }

    /// The command that runs the service's settings program full screen, as
    /// an app runs: in the package folder, with the service's folders as its
    /// unit has them, `GIZLET_LANG` and `GIZLET_SWAP_AB`.
    /// With `run_as`, it runs as that user, the service's own, which owns its state folder.
    pub fn settings_command(&self, package: &App, lang: &str, swap_ab: bool, args: &[String], run_as: Option<&gizlet_base::users::Credentials>) -> Result<std::process::Command, String> {
        let id = package.id();
        let program = package.settings().ok_or_else(|| format!("{id} has no settings program"))?;
        let mut cmd = self.service_command(package, &program, &self.service_runtime(id))?;
        cmd.args(args).env("GIZLET_LANG", lang).env("GIZLET_SWAP_AB", if swap_ab { "1" } else { "0" });
        if let Some(user) = run_as {
            let state = self.service_data(id);
            if gizlet_base::users::is_root() {
                gizlet_base::ownership::make_dir(&state, user.uid, user.gid, 0o700).map_err(|e| format!("{}: {e}", state.display()))?;
            }
            self.run_unprivileged(&mut cmd, id, user).map_err(|e| format!("cannot prepare {id}: {e}"))?;
        }
        Ok(cmd)
    }

    /// The command that runs `program` from the service's package in its
    /// folder, with the service's environment, after making its state folder.
    fn service_command(&self, package: &App, program: &Path, runtime: &Path) -> Result<std::process::Command, String> {
        let id = package.id();
        let state = self.service_data(id);
        private_dir(&state).map_err(|e| format!("{}: {e}", state.display()))?;
        let mut cmd = apps::entry_command(self, program).map_err(|e| format!("cannot prepare {}: {e}", program.display()))?;
        cmd.current_dir(&package.dir)
            .env("GIZLET_SERVICE_ID", id)
            .env("GIZLET_SERVICE_DIR", &package.dir)
            .env("GIZLET_STATE_DIR", &state)
            .env("GIZLET_RUNTIME_DIR", runtime)
            .env("HOME", &state);
        Ok(cmd)
    }
}

/// Overrides `GIZLET_SERVICE_DIR` and `GIZLET_APP_DIR` when a service runs against a read-only
/// overlay view (`effective_app_dir != package_dir`). Sets the command's working directory too
/// when `set_cwd` is true (service daemon whose overlay is already mounted by `ExecStartPre=+`).
pub fn apply_service_overlay_dir(
    cmd: &mut Command,
    package_dir: &Path,
    effective_app_dir: &Path,
    set_cwd: bool,
) {
    if effective_app_dir != package_dir {
        cmd.env("GIZLET_SERVICE_DIR", effective_app_dir)
            .env("GIZLET_APP_DIR", effective_app_dir);
        if set_cwd {
            cmd.current_dir(effective_app_dir);
        }
    }
}

impl Library {

    /// What the daemon of the service `id` runs with besides [`Library::service_command`]'s: its
    /// own cache, and none of root's own HOME and XDG folders, which `gizlet service exec` has as
    /// root (see [`gizlet_base::users::secure_root_env`]).
    fn daemon_env(&self, cmd: &mut std::process::Command, id: &str) {
        gizlet_base::users::clear_root_env(cmd);
        cmd.env("XDG_CACHE_HOME", self.cache_dir(id));
    }

    /// The user the service of `package` runs as, its runtime folder, state
    /// folder and cache made that user's first. Run by `gizlet service exec`
    /// as root without `CAP_DAC_OVERRIDE` or `CAP_FOWNER`, it changes only
    /// what that root may: a folder not yet the service's gets it as owner,
    /// and every boot gives it what is inside ([`crate::layout::prepare`]).
    fn service_user(&self, package: &App, runtime: &Path) -> Result<gizlet_base::users::Credentials, String> {
        let id = package.id();
        let uid = self.package_uid(id)?;
        let cache = self.cache_dir(id);
        if let Some(apps) = cache.parent() {
            self.package_folder(apps).map_err(|e| format!("{}: {e}", apps.display()))?;
        }
        if !cache.is_dir() {
            fs::create_dir(&cache).map_err(|e| format!("{}: {e}", cache.display()))?;
        }
        for dir in [runtime, &self.service_data(id), &cache] {
            give_folder(dir, uid).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        Ok(gizlet_base::users::Credentials::service(uid, &package.manifest.capabilities))
    }

    /// Whether `id` is installed as a service rather than an app.
    pub fn is_service(&self, id: &str) -> bool {
        gizlet_base::names::is_valid_id(id) && !self.apps_dir().join(id).is_dir() && self.services_dir().join(id).is_dir()
    }
}

/// Creates a folder only its owner can enter, if it does not exist. One
/// that exists keeps its mode unless others may enter it, so root without
/// `CAP_FOWNER` leaves a service's own folder as it is.
fn private_dir(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if fs::metadata(dir)?.permissions().mode() & 0o7777 != 0o700 {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        }
    }
    Ok(())
}

/// Makes the folder `dir` the user `uid`'s (group the same), unless it is
/// already: the folder itself, never what a link there points to. A folder
/// root owns becomes 0700 first, while root may still change its mode.
fn give_folder(dir: &Path, uid: u32) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let meta = fs::symlink_metadata(dir)?;
        if !meta.file_type().is_dir() {
            return Err(io::Error::other("not a folder"));
        }
        if meta.uid() == uid && meta.gid() == uid {
            return Ok(());
        }
        if meta.uid() == 0 && meta.mode() & 0o7777 != 0o700 {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        }
        std::os::unix::fs::lchown(dir, Some(uid), Some(uid))
    }
    #[cfg(not(unix))]
    {
        let _ = (dir, uid);
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::testing::{leftovers, manifest_v, package};
    use gizlet_base::testing::temp;
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::{Arc, Mutex};

    /// What the stand-in for systemd knows and was asked.
    #[derive(Default)]
    pub(crate) struct Units {
        pub text: BTreeMap<String, String>,
        pub active: BTreeSet<String>,
        pub failed: BTreeSet<String>,
        /// Each running unit's process holds its running lock.
        held: BTreeMap<String, File>,
        /// Units whose next start fails as soon as their process starts.
        pub crash_on_start: BTreeSet<String>,
        /// Units whose next start exits successfully at once.
        pub exit_on_start: BTreeSet<String>,
        /// Units whose main process exits at once while a child takes long to end.
        pub stopping_on_start: BTreeSet<String>,
        stopping: BTreeSet<String>,
        /// Units that cannot be stopped.
        pub stuck: BTreeSet<String>,
        /// Units that stop this many more times, then cannot be stopped.
        pub stops_left: BTreeMap<String, u32>,
        /// When true, `start()` executes `prepare_service_assets` for units declaring `ExecStartPre=+`.
        pub run_exec_start_pre: bool,
        pub unavailable: bool,
        pub log: Vec<String>,
    }

    /// systemd's stand-in: units kept in memory, started units hold the running lock.
    pub(crate) struct Fake {
        services: PathBuf,
        pub units: Arc<Mutex<Units>>,
    }

    impl Manager for Fake {
        fn available(&self) -> Result<(), String> {
            if self.units.lock().unwrap().unavailable { Err("no service manager here".into()) } else { Ok(()) }
        }
        fn write_unit(&self, unit: &str, text: Option<&str>) -> Result<bool, String> {
            let mut u = self.units.lock().unwrap();
            u.log.push(format!("write {unit} {}", text.is_some()));
            Ok(match text {
                Some(t) => u.text.insert(unit.into(), t.into()).as_deref() != Some(t),
                None => u.text.remove(unit).is_some(),
            })
        }
        fn units(&self) -> Vec<String> {
            self.units.lock().unwrap().text.keys().cloned().collect()
        }
        fn read_unit(&self, unit: &str) -> Option<String> {
            self.units.lock().unwrap().text.get(unit).cloned()
        }
        fn reload(&self) -> Result<(), String> {
            self.units.lock().unwrap().log.push("reload".into());
            Ok(())
        }
        fn start(&self, unit: &str, wait: bool) -> Result<(), String> {
            let (run_pre, unit_text) = {
                let mut u = self.units.lock().unwrap();
                u.log.push(format!("start {unit}{}", if wait { "" } else { " --no-block" }));
                let Some(text) = u.text.get(unit).cloned() else {
                    return Err(format!("Unit {unit} not found."));
                };
                (u.run_exec_start_pre, text)
            };
            if run_pre {
                let id = unit.strip_prefix(UNIT_PREFIX).unwrap().strip_suffix(".service").unwrap();
                if unit_text.lines().any(|l| l.starts_with("ExecStartPre=+") && l.ends_with(&format!(" service prepare-assets {id}"))) {
                    let prefix = Library::unit_prefix(&unit_text).map(PathBuf::from).expect("unit must declare GIZLET_PREFIX");
                    if let Err(e) = Library::new(prefix).prepare_service_assets(id) {
                        let mut u = self.units.lock().unwrap();
                        u.failed.insert(unit.into());
                        return Err(format!("ExecStartPre prepare-assets failed: {e}"));
                    }
                }
            }
            let mut u = self.units.lock().unwrap();
            u.failed.remove(unit);
            if u.crash_on_start.remove(unit) {
                u.failed.insert(unit.into());
                return Ok(());
            }
            if u.exit_on_start.remove(unit) {
                return Ok(());
            }
            if u.stopping_on_start.remove(unit) {
                u.stopping.insert(unit.into());
                return Ok(());
            }
            if u.active.insert(unit.into()) {
                let id = unit.strip_prefix(UNIT_PREFIX).unwrap().strip_suffix(".service").unwrap();
                let file = File::options().create(true).truncate(false).write(true).open(self.services.join(format!(".running-{id}"))).unwrap();
                file.lock_shared().unwrap();
                u.held.insert(unit.into(), file);
            }
            Ok(())
        }
        fn stop(&self, unit: &str) -> Result<(), String> {
            let mut u = self.units.lock().unwrap();
            u.log.push(format!("stop {unit}"));
            if let Some(left) = u.stops_left.get_mut(unit) {
                if *left == 0 {
                    return Err(format!("Job for {unit} failed."));
                }
                *left -= 1;
            }
            if u.stuck.contains(unit) {
                return Err(format!("Job for {unit} failed."));
            }
            u.active.remove(unit);
            u.stopping.remove(unit);
            u.held.remove(unit);
            Ok(())
        }
        fn reset_failed(&self, unit: &str) {
            self.units.lock().unwrap().failed.remove(unit);
        }
        fn states(&self, units: &[String]) -> Result<Vec<UnitState>, String> {
            let u = self.units.lock().unwrap();
            Ok(units
                .iter()
                .map(|unit| {
                    let load = if u.text.contains_key(unit) { "loaded" } else { "not-found" };
                    let (active, sub, result) = if u.active.contains(unit) {
                        ("active", "running", "success")
                    } else if u.stopping.contains(unit) {
                        ("deactivating", "stop-sigterm", "success")
                    } else if u.failed.contains(unit) {
                        ("failed", "failed", "exit-code")
                    } else {
                        ("inactive", "dead", "success")
                    };
                    UnitState { load: load.into(), active: active.into(), sub: sub.into(), result: result.into(), ..UnitState::default() }
                })
                .collect())
        }
        fn probation(&self) -> Duration {
            Duration::ZERO
        }
    }

    /// A library in `dir/prefix` whose services run under a fresh [`Fake`]:
    /// a new one is what a reboot leaves, with the same files.
    pub(crate) fn library(dir: &Path) -> (Library, Arc<Mutex<Units>>) {
        let prefix = dir.join("prefix");
        let units = Arc::new(Mutex::new(Units::default()));
        let fake = Fake { services: std::path::absolute(prefix.join("device/packages/services")).unwrap(), units: units.clone() };
        (Library::with_manager(prefix, Box::new(fake), dir.join("run")), units)
    }

    fn service(dir: &Path, id: &str, version: &str) -> PathBuf {
        let m = manifest_v(id, Some(2), Some("service")).replace("\"0.1.0\"", &format!("{version:?}"));
        package(dir, &m, &[])
    }

    fn app(dir: &Path, id: &str) -> PathBuf {
        package(dir, &manifest_v(id, Some(2), Some("app")), &[])
    }

    const A: &str = "dev.example.clock";
    const B: &str = "dev.example.sync";

    fn unit(id: &str) -> String {
        unit_name(id)
    }

    #[test]
    fn a_unit_never_names_a_user_and_bounds_the_capabilities() {
        let caps = |list: &[&str]| list.iter().map(|c| c.to_string()).collect::<Vec<_>>();
        let bounding = |unit: &str| unit.lines().filter(|l| l.starts_with("CapabilityBoundingSet=")).map(String::from).collect::<Vec<_>>();
        // systemd resolves User= through NSS, which names no app or service: gizlet service exec drops to it.
        let unit = unit_file(A, "/usr/bin/gizlet", "/data", true, &caps(&[]));
        assert_eq!(bounding(&unit), ["CapabilityBoundingSet=CAP_SETUID CAP_SETGID CAP_SETPCAP CAP_CHOWN"], "{unit}");
        for absent in ["User=", "Group=", "DynamicUser", "AmbientCapabilities", "NoNewPrivileges"] {
            assert!(!unit.contains(absent), "{absent} in {unit}");
        }
        let unit = unit_file(A, "/usr/bin/gizlet", "/data", true, &caps(&["CAP_NET_RAW", "CAP_NET_ADMIN"]));
        assert_eq!(bounding(&unit), ["CapabilityBoundingSet=CAP_NET_ADMIN CAP_NET_RAW CAP_SETUID CAP_SETGID CAP_SETPCAP CAP_CHOWN"], "{unit}");
        // One installed before the check never gets more than networking.
        let unit = unit_file(A, "/usr/bin/gizlet", "/data", true, &caps(&["CAP_SYS_ADMIN", "CAP_NET_BIND_SERVICE", "CAP_NET_BIND_SERVICE"]));
        assert_eq!(bounding(&unit), ["CapabilityBoundingSet=CAP_NET_BIND_SERVICE CAP_SETUID CAP_SETGID CAP_SETPCAP CAP_CHOWN"], "{unit}");
        // Elsewhere services run as the user who runs the Launcher.
        let unit = unit_file(A, "/opt/gizlet", "/home/me/gizlet", false, &caps(&["CAP_NET_ADMIN"]));
        assert!(!unit.contains("User=") && !unit.contains("Capabilit") && !unit.contains("Requires=gizlet-data"), "{unit}");
        for line in ["ExecStart=/opt/gizlet service exec dev.example.clock", "Environment=GIZLET_PREFIX=/home/me/gizlet",
                     "RuntimeDirectory=gizlet-services/dev.example.clock", "RuntimeDirectoryMode=0700", "PrivateTmp=yes"] {
            assert!(unit.lines().any(|l| l == line), "{line} in {unit}");
        }
    }

    #[test]
    fn a_service_daemon_gets_none_of_roots_home_or_xdg_folders() {
        let dir = temp("svc-daemon-env");
        let (lib, _units) = library(&dir);
        lib.install(&service(&dir, A, "0.1.0")).unwrap();
        let package = lib.find_service(A).unwrap();
        let runtime = dir.join("runtime");
        let mut cmd = lib.service_command(&package, &package.entry(), &runtime).unwrap();
        // As `gizlet service exec` has it, root, after secure_root_env.
        let (root, _) = gizlet_base::users::root_env(Path::new(gizlet_base::users::ROOT_HOME));
        for (key, value) in &root {
            if *key != "HOME" {
                cmd.env(key, value);
            }
        }
        lib.daemon_env(&mut cmd, A);
        let env: BTreeMap<String, Option<String>> =
            cmd.get_envs().map(|(k, v)| (k.to_string_lossy().into_owned(), v.map(|v| v.to_string_lossy().into_owned()))).collect();
        for (key, value) in &env {
            assert!(!value.as_deref().is_some_and(|v| v.starts_with(gizlet_base::users::ROOT_HOME)), "{key}={value:?}");
        }
        for key in ["XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME"] {
            assert_eq!(env.get(key), Some(&None), "{key} is taken away, not inherited");
        }
        assert_eq!(env["HOME"].as_deref(), Some(lib.service_data(A).to_str().unwrap()), "its HOME is its state");
        assert_eq!(env["XDG_CACHE_HOME"].as_deref(), Some(lib.cache_dir(A).to_str().unwrap()));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_service_without_settings_is_not_installed() {
        let dir = temp("svc-no-settings");
        let (lib, units) = library(&dir);
        let mut m: serde_json::Value = serde_json::from_str(&manifest_v(A, Some(2), Some("service"))).unwrap();
        m.as_object_mut().unwrap().remove("settings");
        let err = lib.install(&package(&dir, &m.to_string(), &[])).unwrap_err();
        assert!(err.contains("not compatible with this Gizlet OS") && err.contains("settings program"), "{err}");
        m["settings"] = "bin/missing".into();
        let err = lib.install(&package(&dir, &m.to_string(), &[])).unwrap_err();
        assert!(err.contains("no such executable"), "{err}");
        assert!(!lib.services_dir().join(A).exists() && !units.lock().unwrap().text.contains_key(&unit(A)));
    }

    #[cfg(unix)]
    #[test]
    fn a_settings_program_packed_without_its_mode_still_installs() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp("svc-settings-mode");
        let (lib, _units) = library(&dir);
        let mut m: serde_json::Value = serde_json::from_str(&manifest_v(A, Some(2), Some("service"))).unwrap();
        m["settings"] = "bin/settings".into();
        // Recorded as 0644, as a zipper that keeps no Unix modes leaves every file.
        let installed = lib.install(&package(&dir, &m.to_string(), &[("bin/settings", b"#!/bin/sh\n", 0o100644)])).unwrap();
        let mode = fs::metadata(installed.dir.join("bin/settings")).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o755);
    }

    #[test]
    fn settings_open_after_an_update_cut_short_before_its_package_was_placed() {
        let dir = temp("svc-settings-cut-short");
        let (lib, _units) = library(&dir);
        lib.install(&service(&dir, A, "0.1.0")).unwrap();
        // Cut short between moving the installed version aside and placing the new one.
        fs::rename(lib.services_dir().join(A), lib.backup_in(&lib.services_dir(), A)).unwrap();
        assert!(!lib.is_service(A));
        let (package, _open) = lib.open_settings(A).unwrap();
        assert_eq!(package.manifest.version, "0.1.0");
        assert!(lib.is_service(A));
    }

    #[test]
    fn open_settings_hold_off_updates_and_uninstalls() {
        let dir = temp("svc-settings-open");
        let (lib, _units) = library(&dir);
        lib.install(&service(&dir, A, "0.1.0")).unwrap();
        let (package, open) = lib.open_settings(A).unwrap();
        let cmd = lib.settings_command(&package, "zh-CN", true, &[], None).unwrap();
        let env: std::collections::BTreeMap<_, _> =
            cmd.get_envs().map(|(k, v)| (k.to_string_lossy().into_owned(), v.map(|v| v.to_string_lossy().into_owned()))).collect();
        assert_eq!(cmd.get_program(), package.dir.join("bin/hello").as_os_str());
        assert_eq!(env["GIZLET_LANG"].as_deref(), Some("zh-CN"));
        assert_eq!(env["GIZLET_SWAP_AB"].as_deref(), Some("1"));
        assert_eq!(env["GIZLET_STATE_DIR"].as_deref(), lib.service_data(A).to_str());
        assert_eq!(env["GIZLET_RUNTIME_DIR"].as_deref(), lib.service_runtime(A).to_str());
        assert!(lib.service_data(A).is_dir());
        let err = lib.install(&service(&dir, A, "0.2.0")).unwrap_err();
        assert!(err.contains("settings of dev.example.clock are open"), "{err}");
        assert!(lib.remove(A).unwrap_err().contains("close them first"));
        // Stopping and starting it from its own settings still works.
        assert_eq!(lib.stop_service(A).unwrap().state, State::Stopped);
        assert_eq!(lib.start_service(A).unwrap().state, State::Running);
        drop(open);
        assert_eq!(lib.install(&service(&dir, A, "0.2.0")).unwrap().manifest.version, "0.2.0");
        lib.remove(A).unwrap();
        assert!(!lib.settings_lock(A).exists());
        assert!(lib.open_settings(A).unwrap_err().contains("not installed"));
        // A lock on a file an uninstall removed is not taken for the new one's.
        lib.install(&service(&dir, A, "0.3.0")).unwrap();
        let stale = crate::apps::lock_shared(&lib.settings_lock(A)).unwrap();
        fs::remove_file(lib.settings_lock(A)).unwrap();
        let (_, open) = lib.open_settings(A).unwrap();
        assert!(lib.remove(A).unwrap_err().contains("close them first"), "the run holds the lock file now in place");
        drop((open, stale));
        lib.remove(A).unwrap();
    }

    #[test]
    fn installs_and_controls_a_service() {
        let dir = temp("svc-cycle");
        let (lib, units) = library(&dir);
        let installed = lib.install(&service(&dir, A, "0.1.0")).unwrap();
        assert_eq!(installed.dir, lib.services_dir().join(A));
        assert!(lib.scan().is_empty(), "a service is not on the shelf");
        assert!(lib.open_for_run(A).unwrap_err().contains("is a service, not an app"));
        assert!(!lib.apps_dir().join(format!(".running-{A}")).exists(), "refusing to run it leaves nothing behind");
        let text = units.lock().unwrap().text[&unit(A)].clone();
        for line in [
            "Type=exec",
            &format!(" service exec {A}\n"),
            &format!("RuntimeDirectory=gizlet-services/{A}\n"),
            "KillMode=control-group",
            "Restart=on-failure",
            "PrivateTmp=yes",
            &format!("SyslogIdentifier={A}\n"),
        ] {
            assert!(text.contains(line), "{line:?} in\n{text}");
        }
        // A new service runs and starts at boot.
        let s = lib.service(A).unwrap();
        assert_eq!((s.state.clone(), s.boot), (State::Running, true));
        assert_eq!(lib.services().unwrap().len(), 1);
        assert_eq!(lib.stop_service(A).unwrap().state, State::Stopped);
        assert_eq!(lib.start_service(A).unwrap().state, State::Running);
        assert!(!lib.set_service_boot(A, false).unwrap().boot);
        assert_eq!(lib.restart_service(A).unwrap().state, State::Running);
        // After a reboot nothing is registered: boot registers it and starts only what starts at boot.
        drop((lib, units));
        let (lib, units) = library(&dir);
        assert_eq!(lib.boot_services().unwrap(), Vec::<String>::new());
        assert!(units.lock().unwrap().text.contains_key(&unit(A)));
        assert_eq!(lib.service(A).unwrap().state, State::Stopped);
        lib.set_service_boot(A, true).unwrap();
        drop((lib, units));
        let (lib, units) = library(&dir);
        assert_eq!(lib.boot_services().unwrap(), [A]);
        assert!(units.lock().unwrap().log.contains(&format!("start {} --no-block", unit(A))));
        assert_eq!(leftovers(&lib), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn update_keeps_state_and_running() {
        let dir = temp("svc-update");
        let (lib, units) = library(&dir);
        lib.install(&service(&dir, A, "0.1.0")).unwrap();
        fs::create_dir_all(lib.service_data(A)).unwrap();
        fs::write(lib.service_data(A).join("state"), "kept").unwrap();
        lib.set_service_boot(A, false).unwrap();
        units.lock().unwrap().log.clear();
        let updated = lib.install(&service(&dir, A, "0.2.0")).unwrap();
        assert_eq!(updated.manifest.version, "0.2.0");
        let log = units.lock().unwrap().log.clone();
        let (stop, start) = (format!("stop {}", unit(A)), format!("start {}", unit(A)));
        assert!(log.iter().position(|l| *l == stop) < log.iter().position(|l| *l == start), "{log:?}");
        let s = lib.service(A).unwrap();
        assert_eq!((s.state, s.boot), (State::Running, false), "it runs again and keeps its boot choice");
        assert_eq!(fs::read_to_string(lib.service_data(A).join("state")).unwrap(), "kept");
        // A stopped service stays stopped through an update.
        lib.stop_service(A).unwrap();
        lib.install(&service(&dir, A, "0.3.0")).unwrap();
        assert_eq!(lib.service(A).unwrap().state, State::Stopped);
        assert_eq!(leftovers(&lib), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn failed_update_brings_back_the_previous_version() {
        let dir = temp("svc-rollback");
        let (lib, units) = library(&dir);
        lib.install(&service(&dir, A, "0.1.0")).unwrap();
        units.lock().unwrap().crash_on_start.insert(unit(A));
        let err = lib.install(&service(&dir, A, "0.2.0")).unwrap_err();
        assert!(err.contains("0.2.0 did not start") && err.contains("0.1.0 is back and running"), "{err}");
        let s = lib.service(A).unwrap();
        assert_eq!((s.package.manifest.version.as_str(), s.state), ("0.1.0", State::Running));
        // Exiting at once, even successfully, is not starting.
        units.lock().unwrap().exit_on_start.insert(unit(A));
        let err = lib.install(&service(&dir, A, "0.2.0")).unwrap_err();
        assert!(err.contains("it exited (success)") && err.contains("0.1.0 is back and running"), "{err}");
        assert_eq!(lib.service(A).unwrap().package.manifest.version, "0.1.0");
        // Nor is a main process that exits while a child lingers.
        units.lock().unwrap().stopping_on_start.insert(unit(A));
        let err = lib.install(&service(&dir, A, "0.2.0")).unwrap_err();
        assert!(err.contains("main process exited") && err.contains("0.1.0 is back and running"), "{err}");
        assert_eq!(lib.service(A).unwrap().package.manifest.version, "0.1.0");
        assert_eq!(leftovers(&lib), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_update_cut_short_before_it_started_is_undone() {
        let dir = temp("svc-power-loss");
        let (lib, units) = library(&dir);
        lib.install(&service(&dir, A, "0.1.0")).unwrap();
        // Power is lost after 0.2.0 took its place, before it was confirmed to start:
        // the backup and the new version are both there.
        lib.stop_service(A).unwrap();
        let (dest, backup) = (lib.services_dir().join(A), lib.backup_in(&lib.services_dir(), A));
        fs::rename(&dest, &backup).unwrap();
        fs::create_dir_all(dest.join("bin")).unwrap();
        let newer = manifest_v(A, Some(2), Some("service")).replace("\"0.1.0\"", "\"0.2.0\"");
        fs::write(dest.join(crate::apps::MANIFEST), newer).unwrap();
        fs::write(dest.join("bin/hello"), "#!/bin/sh\n").unwrap();
        drop((lib, units));
        let (lib, _units) = library(&dir);
        // Its settings do not open on the unconfirmed version, and settings open
        // on it keep recovery from replacing it until they close.
        assert!(lib.open_settings(A).is_ok(), "opening settings recovers first");
        assert_eq!(lib.find_service(A).unwrap().manifest.version, "0.1.0");
        fs::rename(&dest, lib.backup_in(&lib.services_dir(), A)).unwrap();
        fs::create_dir_all(dest.join("bin")).unwrap();
        fs::write(dest.join(crate::apps::MANIFEST), manifest_v(A, Some(2), Some("service")).replace("\"0.1.0\"", "\"0.2.0\"")).unwrap();
        fs::write(dest.join("bin/hello"), "#!/bin/sh\n").unwrap();
        let held = crate::apps::lock_shared(&lib.settings_lock(A)).unwrap();
        lib.recover();
        assert_eq!(lib.find_service(A).unwrap().manifest.version, "0.2.0", "recovery waits for the settings to close");
        drop(held);
        assert_eq!(lib.boot_services().unwrap(), [A]);
        let s = lib.service(A).unwrap();
        assert_eq!((s.package.manifest.version.as_str(), s.state), ("0.1.0", State::Running));
        assert_eq!(leftovers(&lib), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_rollback_cut_short_is_finished_and_runs_the_previous_version() {
        let dir = temp("svc-rollback-cut");
        let (lib, units) = library(&dir);
        lib.install(&service(&dir, A, "0.1.0")).unwrap();
        // 0.2.0 crashes, and the rollback cannot stop it: the update's own stop is the last that works.
        units.lock().unwrap().crash_on_start.insert(unit(A));
        units.lock().unwrap().stops_left.insert(unit(A), 1);
        let err = lib.install(&service(&dir, A, "0.2.0")).unwrap_err();
        assert!(err.contains("restoring 0.1.0 failed"), "{err}");
        assert!(lib.restart_flag(A).exists(), "the flag stays for recovery");
        // Once systemd can stop it again, the next read finishes the rollback and runs 0.1.0.
        units.lock().unwrap().stops_left.remove(&unit(A));
        let s = lib.services().unwrap().remove(0);
        assert_eq!((s.package.manifest.version.as_str(), s.state), ("0.1.0", State::Running));
        assert!(!lib.restart_flag(A).exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_update_that_cannot_be_committed_is_undone() {
        let dir = temp("svc-commit");
        let (lib, _units) = library(&dir);
        lib.install(&service(&dir, A, "0.1.0")).unwrap();
        // A file where the backup would be renamed to: the rename fails, as on a full disk.
        let blocker = lib.services_dir().join(format!(".remove-{A}-{}-old", std::process::id()));
        fs::write(&blocker, "").unwrap();
        let err = lib.install(&service(&dir, A, "0.2.0")).unwrap_err();
        assert!(err.contains("started, but its update cannot be confirmed") && err.contains("0.1.0 is back and running"), "{err}");
        let s = lib.service(A).unwrap();
        assert_eq!((s.package.manifest.version.as_str(), s.state), ("0.1.0", State::Running));
        fs::remove_file(&blocker).unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_new_service_that_does_not_start_is_not_installed() {
        let dir = temp("svc-crash");
        let (lib, units) = library(&dir);
        units.lock().unwrap().crash_on_start.insert(unit(A));
        let err = lib.install(&service(&dir, A, "0.1.0")).unwrap_err();
        assert!(err.contains("did not start") && err.contains("it was not installed"), "{err}");
        assert_nothing_left(&lib, &units, A);
        // Once it starts, it installs.
        lib.install(&service(&dir, A, "0.1.0")).unwrap();
        assert_eq!(lib.service(A).unwrap().state, State::Running);
        let _ = fs::remove_dir_all(&dir);
    }

    fn assert_nothing_left(lib: &Library, units: &Arc<Mutex<Units>>, id: &str) {
        let u = units.lock().unwrap();
        assert!(!u.text.contains_key(&unit(id)) && !u.active.contains(&unit(id)), "{id} is unregistered and stopped");
        assert!(!u.held.contains_key(&unit(id)), "no process of {id} remains");
        for path in [lib.services_dir().join(id), lib.running_in(&lib.services_dir(), id), lib.service_runtime(id), lib.restart_flag(id)] {
            assert!(!path.exists(), "{} remains", path.display());
        }
        assert_eq!(leftovers(lib), 0);
        let hidden: Vec<String> = fs::read_dir(lib.services_dir())
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with('.') && n.contains(id))
            .collect();
        assert!(hidden.is_empty(), "{hidden:?} remain");
    }

    #[test]
    fn uninstall_removes_a_running_service_completely() {
        let dir = temp("svc-uninstall");
        let (lib, units) = library(&dir);
        lib.install(&service(&dir, A, "0.1.0")).unwrap();
        lib.install(&service(&dir, B, "0.1.0")).unwrap();
        lib.install(&app(&dir, "dev.example.game")).unwrap();
        for dir in [lib.service_data(A), lib.service_runtime(A)] {
            fs::create_dir_all(dir.join("sub")).unwrap();
            fs::write(dir.join("sub/file"), "x").unwrap();
        }
        fs::create_dir_all(lib.service_data(B)).unwrap();
        assert_eq!(lib.remove(A).unwrap(), Kind::Service);
        assert_nothing_left(&lib, &units, A);
        assert_eq!(fs::read_to_string(lib.service_data(A).join("sub/file")).unwrap(), "x", "the profile keeps its state");
        assert!(!lib.enabled().contains(A), "the profile no longer starts it at boot");
        // Unrelated services and apps stay.
        assert_eq!(lib.service(B).unwrap().state, State::Running);
        assert!(lib.service_data(B).is_dir());
        assert_eq!(lib.scan().len(), 1);
        // It stays gone after a reboot, and installs again.
        drop((lib, units));
        let (lib, units) = library(&dir);
        assert_eq!(lib.boot_services().unwrap(), [B]);
        assert!(!units.lock().unwrap().text.contains_key(&unit(A)));
        lib.install(&service(&dir, A, "0.1.0")).unwrap();
        assert_eq!(lib.service(A).unwrap().state, State::Running);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn uninstall_says_what_to_do_when_it_cannot_finish() {
        let dir = temp("svc-stuck");
        let (lib, units) = library(&dir);
        lib.install(&service(&dir, A, "0.1.0")).unwrap();
        units.lock().unwrap().stuck.insert(unit(A));
        let err = lib.remove(A).unwrap_err();
        assert!(err.contains("cannot stop") && err.contains("restart the device") && err.contains(&format!("gizlet uninstall {A}")), "{err}");
        assert!(lib.services_dir().join(A).is_dir(), "nothing was removed");
        assert!(!lib.service(A).unwrap().boot, "it no longer starts at boot");
        // After the restart it does not start, and uninstalls.
        drop((lib, units));
        let (lib, units) = library(&dir);
        assert!(lib.boot_services().unwrap().is_empty());
        lib.remove(A).unwrap();
        assert_nothing_left(&lib, &units, A);

        // A copy started by hand, outside its unit, is reported too.
        lib.install(&service(&dir, A, "0.1.0")).unwrap();
        lib.stop_service(A).unwrap();
        let by_hand = lib.hold_running(&lib.services_dir(), A).unwrap();
        let err = lib.remove(A).unwrap_err();
        assert!(err.contains("outside") && err.contains(&format!("gizlet service exec {A}")), "{err}");
        drop(by_hand);
        lib.remove(A).unwrap();

        // A runtime folder that cannot be deleted keeps the package, so uninstalling again finishes.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            lib.install(&service(&dir, A, "0.1.0")).unwrap();
            let locked = lib.service_runtime(A).join("locked");
            fs::create_dir_all(locked.join("inner")).unwrap();
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o500)).unwrap();
            let err = lib.remove(A).unwrap_err();
            assert!(err.contains("stopped and unregistered") && err.contains("cannot be deleted"), "{err}");
            // It is no longer installed, and the uninstall stays marked until it finishes.
            assert!(lib.uninstalling(A).is_dir() && lib.services().unwrap().is_empty());
            assert!(lib.install(&service(&dir, A, "0.1.0")).unwrap_err().contains("did not finish"));
            assert!(lib.remove(A).unwrap_err().contains("cannot be deleted"), "uninstalling again says why it still cannot");
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
            assert_eq!(lib.remove(A).unwrap(), Kind::Service);
            assert_nothing_left(&lib, &units, A);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_uninstall_cut_short_is_finished() {
        let dir = temp("svc-uninstall-cut");
        let (lib, units) = library(&dir);
        lib.install(&service(&dir, A, "0.1.0")).unwrap();
        fs::create_dir_all(lib.service_data(A).join("deep")).unwrap();
        // Power is lost once it is stopped and marked, before its state is deleted.
        lib.stop_service(A).unwrap();
        fs::rename(lib.services_dir().join(A), lib.uninstalling(A)).unwrap();
        drop((lib, units));
        let (lib, units) = library(&dir);
        let text = lib.unit_text(A).unwrap();
        units.lock().unwrap().text.insert(unit(A), text);
        assert!(lib.boot_services().unwrap().is_empty(), "it does not start again");
        assert_nothing_left(&lib, &units, A);
        assert!(lib.service_data(A).join("deep").is_dir(), "the profile keeps its state");
        // Uninstalling it again once recovery has finished says it is gone.
        assert!(lib.remove(A).unwrap_err().contains("not installed"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_confirmed_update_keeps_its_version_whatever_cuts_short_the_cleanup() {
        let dir = temp("svc-cleanup-cut");
        let (lib, _units) = library(&dir);
        lib.install(&service(&dir, A, "0.1.0")).unwrap();
        lib.install(&service(&dir, A, "0.2.0")).unwrap();
        // The deletion of the committed backup is cut short partway.
        let half = lib.services_dir().join(format!(".remove-{A}-1"));
        fs::create_dir_all(half.join("bin")).unwrap();
        lib.scan();
        assert!(!half.exists());
        assert_eq!(lib.service(A).unwrap().package.manifest.version, "0.2.0");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn listing_services_recovers_an_interrupted_update() {
        let dir = temp("svc-list-recovers");
        let (lib, _units) = library(&dir);
        lib.install(&service(&dir, A, "0.1.0")).unwrap();
        // The installer is killed after moving the running version aside, before the new one is in place.
        fs::create_dir_all(lib.run_dir()).unwrap();
        fs::write(lib.restart_flag(A), "").unwrap();
        lib.manager().stop(&unit(A)).unwrap();
        fs::rename(lib.services_dir().join(A), lib.backup_in(&lib.services_dir(), A)).unwrap();
        let listed = lib.services().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!((listed[0].id(), &listed[0].state), (A, &State::Running));
        // While another process holds the library, reading neither waits nor recovers.
        let held = lib.lock_waiting().unwrap();
        fs::rename(lib.services_dir().join(A), lib.backup_in(&lib.services_dir(), A)).unwrap();
        assert!(lib.services().unwrap().is_empty());
        drop(held);
        assert_eq!(lib.service(A).unwrap().package.manifest.version, "0.1.0");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_first_install_cut_short_before_it_started_is_removed() {
        let dir = temp("svc-first-cut");
        let (lib, units) = library(&dir);
        lib.install(&service(&dir, A, "0.1.0")).unwrap();
        assert!(!lib.unconfirmed(A).exists(), "a confirmed install leaves no marker");
        // Power is lost while the new service is on probation: it is in place and set to start at boot.
        fs::write(lib.unconfirmed(A), "").unwrap();
        fs::create_dir_all(lib.service_data(A)).unwrap();
        drop((lib, units));
        let (lib, units) = library(&dir);
        assert!(lib.boot_services().unwrap().is_empty(), "boot does not start it");
        assert_nothing_left(&lib, &units, A);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_update_cut_short_while_stopping_runs_the_service_again() {
        let dir = temp("svc-killed-stop");
        let (lib, _units) = library(&dir);
        lib.install(&service(&dir, A, "0.1.0")).unwrap();
        // The installer is killed once it has stopped the service, before making a backup.
        fs::create_dir_all(lib.run_dir()).unwrap();
        fs::write(lib.restart_flag(A), "").unwrap();
        lib.manager().stop(&unit(A)).unwrap();
        let s = lib.services().unwrap().remove(0);
        assert_eq!((s.package.manifest.version.as_str(), s.state), ("0.1.0", State::Running));
        assert!(!lib.restart_flag(A).exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_update_cut_short_in_this_boot_runs_the_previous_version() {
        let dir = temp("svc-killed-update");
        let (lib, units) = library(&dir);
        lib.install(&service(&dir, A, "0.1.0")).unwrap();
        // The installer is killed while 0.2.0 is on probation: the flag that 0.1.0 ran is still there.
        fs::create_dir_all(lib.run_dir()).unwrap();
        fs::write(lib.restart_flag(A), "").unwrap();
        lib.manager().stop(&unit(A)).unwrap();
        let (dest, backup) = (lib.services_dir().join(A), lib.backup_in(&lib.services_dir(), A));
        fs::rename(&dest, &backup).unwrap();
        fs::create_dir_all(dest.join("bin")).unwrap();
        let newer = manifest_v(A, Some(2), Some("service")).replace("\"0.1.0\"", "\"0.2.0\"");
        fs::write(dest.join(crate::apps::MANIFEST), newer).unwrap();
        fs::write(dest.join("bin/hello"), "#!/bin/sh\n").unwrap();
        lib.manager().start(&unit(A), true).unwrap();
        // The launcher's next scan recovers it: 0.1.0 is back and running.
        lib.scan();
        let s = lib.service(A).unwrap();
        assert_eq!((s.package.manifest.version.as_str(), s.state), ("0.1.0", State::Running));
        assert!(!lib.restart_flag(A).exists() && !backup.exists());
        assert!(units.lock().unwrap().log.contains(&format!("start {} --no-block", unit(A))));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn another_prefix_leaves_running_services_alone() {
        let dir = temp("svc-two-prefixes");
        let (lib, _units) = library(&dir);
        lib.install(&service(&dir, A, "0.1.0")).unwrap();
        fs::create_dir_all(lib.service_runtime(A)).unwrap();
        fs::write(lib.service_runtime(A).join("control.sock"), "").unwrap();
        // A second library, as with GIZLET_PREFIX, shares the runtime folder and the service manager.
        let other_prefix = std::path::absolute(dir.join("other")).unwrap();
        let fake = Fake { services: other_prefix.join("device/packages/services"), units: _units.clone() };
        let other = Library::with_manager(other_prefix, Box::new(fake), dir.join("run"));
        other.install(&app(&dir, "dev.example.game")).unwrap();
        assert!(other.boot_services().unwrap().is_empty());
        assert!(lib.service_runtime(A).join("control.sock").exists());
        assert!(_units.lock().unwrap().text.contains_key(&unit(A)), "the other library's units stay registered");
        // Nor can it take over the unit with a service of the same ID.
        let err = other.install(&service(&dir, A, "0.2.0")).unwrap_err();
        assert!(err.contains("it is left alone"), "{err}");
        assert!(!other.services_dir().join(A).exists());
        let s = lib.service(A).unwrap();
        assert_eq!((s.package.manifest.version.as_str(), s.state), ("0.1.0", State::Running));
        // Finishing an old uninstall of that ID there leaves this prefix's runtime folder alone.
        fs::create_dir_all(other.uninstalling(A)).unwrap();
        other.scan();
        assert!(!other.uninstalling(A).exists());
        assert!(lib.service_runtime(A).join("control.sock").exists());
        // After a reboot the other prefix installs the same ID first; booting this one leaves it alone.
        drop((lib, other, _units));
        let shared: Arc<Mutex<Units>> = Default::default();
        let prefix = std::path::absolute(dir.join("prefix")).unwrap();
        let lib = Library::with_manager(prefix.clone(), Box::new(Fake { services: prefix.join("device/packages/services"), units: shared.clone() }), dir.join("run"));
        let other_prefix = std::path::absolute(dir.join("other")).unwrap();
        let other = Library::with_manager(other_prefix.clone(), Box::new(Fake { services: other_prefix.join("device/packages/services"), units: shared.clone() }), dir.join("run"));
        other.install(&service(&dir, A, "0.2.0")).unwrap();
        other.stop_service(A).unwrap();
        assert!(lib.boot_services().unwrap_err().contains("it is left alone"));
        assert!(!shared.lock().unwrap().active.contains(&unit(A)), "the other prefix's stopped service stays stopped");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn apps_and_services_do_not_share_ids() {
        let dir = temp("svc-kinds");
        let (lib, _) = library(&dir);
        lib.install(&app(&dir, A)).unwrap();
        assert!(lib.install(&service(&dir, A, "0.1.0")).unwrap_err().contains("installed as an app"));
        assert!(lib.start_service(A).unwrap_err().contains("is an app, not a service"));
        lib.remove(A).unwrap();
        lib.install(&service(&dir, A, "0.1.0")).unwrap();
        assert!(lib.install(&app(&dir, A)).unwrap_err().contains("installed as a service"));
        assert_eq!(leftovers(&lib), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn recovers_interrupted_updates_and_uninstalls() {
        let dir = temp("svc-recover");
        let (lib, units) = library(&dir);
        lib.install(&service(&dir, A, "0.1.0")).unwrap();
        lib.stop_service(A).unwrap();
        // Cut short after the installed copy became the backup.
        fs::rename(lib.services_dir().join(A), lib.backup_in(&lib.services_dir(), A)).unwrap();
        assert_eq!(lib.services().unwrap().len(), 1, "reading the services puts it back");
        assert_eq!(lib.boot_services().unwrap(), [A]);
        // What an uninstall cut short leaves of a service no longer installed.
        let gone = "dev.example.gone";
        fs::create_dir_all(lib.service_data(gone)).unwrap();
        fs::write(lib.running_in(&lib.services_dir(), gone), "").unwrap();
        fs::create_dir_all(lib.services_dir().join(format!(".remove-{gone}-1"))).unwrap();
        let text = lib.unit_text(gone).unwrap();
        units.lock().unwrap().text.insert(unit(gone), text);
        lib.boot_services().unwrap();
        assert_nothing_left(&lib, &units, gone);
        assert!(lib.service_data(gone).is_dir(), "the profile keeps the state of a service no longer installed");
        assert!(lib.services_dir().join(A).is_dir());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn services_need_a_service_manager() {
        let dir = temp("svc-none");
        let (lib, units) = library(&dir);
        units.lock().unwrap().unavailable = true;
        let err = lib.install(&service(&dir, A, "0.1.0")).unwrap_err();
        assert!(err.contains("cannot install the service") && err.contains("no service manager"), "{err}");
        assert!(!lib.services_dir().join(A).exists());
        assert_eq!(leftovers(&lib), 0);
        // With nothing installed, boot needs no manager.
        assert!(lib.boot_services().unwrap().is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reads_systemctl_show() {
        let state = UnitState { active: "activating".into(), sub: "auto-restart".into(), result: "exit-code".into(), restarts: 1, ..UnitState::default() };
        assert_eq!(State::of(&state), State::Restarting("exit-code".into()));
        assert!(State::of(&state).on(), "a restarting service shows as on, so its switch stops it");
        assert!(state.start_problem().unwrap().contains("restarted"));
        let clean = UnitState { active: "inactive".into(), sub: "dead".into(), result: "success".into(), ..UnitState::default() };
        assert_eq!((State::of(&clean), clean.running()), (State::Stopped, false));
        assert_eq!(clean.start_problem().as_deref(), Some("it exited (success)"));
        let up = UnitState { active: "active".into(), sub: "running".into(), result: "success".into(), ..UnitState::default() };
        assert_eq!(up.start_problem(), None);
        let left = UnitState { cgroup: "/system.slice/x.service".into(), ..clean };
        assert!(left.running(), "processes left in its control group still run");
    }

    #[test]
    fn service_with_local_assets_uses_systemd_bind_mounts_without_cap_sys_admin() {
        let caps = |list: &[&str]| list.iter().map(|c| c.to_string()).collect::<Vec<_>>();
        let mounts = ServiceAssetMounts {
            bind_ro: vec![
                ServiceBindMount {
                    source: PathBuf::from("/media/tf2/svc-data"),
                    target: PathBuf::from("/data/device/packages/services/dev.example.clock/data"),
                    optional: false,
                },
                ServiceBindMount {
                    source: PathBuf::from("/media/tf2/My Data/rom:1.bin"),
                    target: PathBuf::from("/data/device/packages/services/dev.example.clock/rom.bin"),
                    optional: true,
                },
            ],
            has_local_assets: true,
            has_root_overlay: true,
        };
        let unit_text = unit_file_with_assets(
            A,
            "/usr/bin/gizlet",
            "/data",
            true,
            &caps(&["CAP_SYS_ADMIN", "CAP_NET_BIND_SERVICE"]),
            &mounts,
        )
        .unwrap();
        let bounding: Vec<&str> = unit_text.lines().filter(|l| l.starts_with("CapabilityBoundingSet=")).collect();
        assert_eq!(
            bounding,
            ["CapabilityBoundingSet=CAP_NET_BIND_SERVICE CAP_SETUID CAP_SETGID CAP_SETPCAP CAP_CHOWN"],
            "service daemon must NEVER receive CAP_SYS_ADMIN:\n{unit_text}"
        );
        assert!(
            unit_text.lines().any(|l| l == format!("ExecStartPre=+/usr/bin/gizlet service prepare-assets {A}")),
            "expected privileged ExecStartPre in:\n{unit_text}"
        );
        assert!(
            unit_text.lines().any(|l| l == format!("ExecStopPost=+/usr/bin/gizlet service cleanup-assets {A}")),
            "expected privileged ExecStopPost for root overlay in:\n{unit_text}"
        );
        assert!(
            unit_text.lines().any(|l| l == "BindReadOnlyPaths=/media/tf2/svc-data:/data/device/packages/services/dev.example.clock/data"),
            "expected required BindReadOnlyPaths in:\n{unit_text}"
        );
        assert!(
            unit_text.lines().any(|l| l == "BindReadOnlyPaths=\"-/media/tf2/My Data/rom\\:1.bin:/data/device/packages/services/dev.example.clock/rom.bin\""),
            "expected escaped optional BindReadOnlyPaths in:\n{unit_text}"
        );

        // End-to-end: install a Schema 5 service with a bound local dir + optional slot, verify
        // `unit_text` emits `BindReadOnlyPaths=` and `manual_bind` refreshes the registered unit.
        let dir = temp("svc-local-assets");
        let (lib, units) = library(&dir);
        let svc_id = "dev.example.assetsvc";
        let manifest = serde_json::json!({
            "schema": 5,
            "kind": "service",
            "id": svc_id,
            "name": "Asset Service",
            "version": "1.0.0",
            "runtime": 1,
            "target": apps::device_target(),
            "tier": "lite",
            "entry": "bin/hello",
            "settings": "bin/hello",
            "assets": [
                { "name": "models", "kind": "dir", "mount": "models", "download": false, "required": true },
                { "name": "extra", "kind": "dir", "mount": "extra", "download": false, "required": false }
            ]
        });
        let pkg_path = package(&dir, &manifest.to_string(), &[]);
        lib.install(&pkg_path).unwrap();

        // Before binding the required local slot, `prepare_service_assets` refuses cleanly.
        assert!(lib.prepare_service_assets(svc_id).is_err(), "unbound required slot must block prepare-assets");

        let tf2 = dir.join("tf2");
        let models_dir = tf2.join("models-v1");
        let extra_dir = tf2.join("extra-v1");
        fs::create_dir_all(&models_dir).unwrap();
        fs::create_dir_all(&extra_dir).unwrap();
        fs::write(models_dir.join("weights.bin"), b"weights").unwrap();
        fs::write(extra_dir.join("opt.bin"), b"opt").unwrap();
        let canon_models = fs::canonicalize(&models_dir).unwrap();
        let canon_extra = fs::canonicalize(&extra_dir).unwrap();
        let mounted = crate::local_assets::MountedVolumes::detect();
        crate::local_assets::manual_bind(&lib, svc_id, "models", &models_dir, &mounted).unwrap();
        crate::local_assets::manual_bind(&lib, svc_id, "extra", &extra_dir, &mounted).unwrap();

        let text = units.lock().unwrap().text.get(&unit(svc_id)).cloned().expect("unit refreshed on bind");
        let pkg_dir = lib.services_dir().join(svc_id);
        let req_line = format!("BindReadOnlyPaths={}:{}", canon_models.display(), pkg_dir.join("models").display());
        let opt_line = format!("BindReadOnlyPaths=-{}:{}", canon_extra.display(), pkg_dir.join("extra").display());
        assert!(text.lines().any(|l| l == req_line), "missing `{req_line}` in:\n{text}");
        assert!(text.lines().any(|l| l == opt_line), "missing `{opt_line}` in:\n{text}");
        assert!(text.lines().any(|l| l.starts_with("ExecStartPre=+") && l.ends_with(&format!(" service prepare-assets {svc_id}"))), "missing ExecStartPre=+ in:\n{text}");
        assert!(!text.contains("CAP_SYS_ADMIN"), "service unit must never contain CAP_SYS_ADMIN:\n{text}");

        // `prepare_service_assets` succeeds once required slots are ready.
        lib.prepare_service_assets(svc_id).unwrap();

        // If bound to an offline TF2 volume UUID, `unit_text` omits the offline BindReadOnlyPaths
        // while keeping `ExecStartPre=+`, and `prepare_service_assets` fails with offline error.
        let offline_mounted = crate::local_assets::MountedVolumes::from_volumes(vec![
            crate::local_assets::VolumeInfo {
                key: "uuid:OFFLINE-TF2".into(),
                label: "TF2".into(),
                mount_root: fs::canonicalize(&tf2).unwrap(),
            },
        ]);
        crate::local_assets::manual_bind(&lib, svc_id, "models", &models_dir, &offline_mounted).unwrap();
        let offline_text = units.lock().unwrap().text.get(&unit(svc_id)).cloned().unwrap();
        assert!(!offline_text.contains(&req_line), "offline slot must not emit stale BindReadOnlyPaths:\n{offline_text}");
        assert!(offline_text.lines().any(|l| l == opt_line), "online optional slot remains bound:\n{offline_text}");
        assert!(lib.prepare_service_assets(svc_id).unwrap_err().contains("offline"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn scan_roots_discovers_sideloaded_service_detect_rules_and_refreshes_unit() {
        let dir = temp("svc-scan-roots");
        let (lib, units) = library(&dir);
        let svc_id = "dev.example.scansvc";
        let manifest = serde_json::json!({
            "schema": 5,
            "kind": "service",
            "id": svc_id,
            "name": "Scan Service",
            "version": "1.0.0",
            "runtime": 1,
            "target": apps::device_target(),
            "tier": "lite",
            "entry": "bin/hello",
            "settings": "bin/hello",
            "assets": [{
                "name": "models",
                "kind": "dir",
                "mount": "models",
                "download": false,
                "required": true,
                "detect": [{ "files": ["sideloaded-svc-unique.model"] }]
            }]
        });
        let pkg_path = package(&dir, &manifest.to_string(), &[]);
        lib.install(&pkg_path).unwrap();
        let rules_after_install = crate::local_assets::load_rules(lib.prefix());
        assert!(rules_after_install.entries.iter().any(|e| {
            e.id == svc_id
                && e.asset == "models"
                && e.source == crate::local_assets::AssetRuleSource::Installed
        }));

        let storage = dir.join("tf2");
        let model_dir = storage.join("ai-pack");
        fs::create_dir_all(&model_dir).unwrap();
        fs::write(model_dir.join("sideloaded-svc-unique.model"), b"MODEL-WEIGHTS").unwrap();

        // Pass an EMPTY Store rules file so the rule MUST come from the installed service's manifest!
        let mounted = crate::local_assets::MountedVolumes::detect();
        let summary = crate::local_assets::scan_roots(
            &lib,
            &crate::local_assets::AssetRulesFile::default(),
            std::slice::from_ref(&storage),
            &mounted,
        )
        .unwrap();
        assert_eq!(summary.matches_found, 1);
        assert_eq!(summary.auto_bindings_updated, 1);

        let bindings = crate::local_assets::load_bindings(lib.prefix());
        let canon_model_dir = fs::canonicalize(&model_dir).unwrap();
        assert_eq!(bindings.apps[svc_id]["models"].mode, crate::local_assets::BindingMode::Auto);
        assert_eq!(bindings.apps[svc_id]["models"].path, canon_model_dir.to_string_lossy());

        // Registered systemd unit must also be refreshed automatically with `BindReadOnlyPaths=`.
        let unit_text = units.lock().unwrap().text.get(&unit(svc_id)).cloned().unwrap();
        let expected_bind = format!(
            "BindReadOnlyPaths={}:{}",
            canon_model_dir.display(),
            lib.services_dir().join(svc_id).join("models").display()
        );
        assert!(
            unit_text.lines().any(|l| l == expected_bind),
            "expected `{expected_bind}` in refreshed unit:\n{unit_text}"
        );
        lib.remove(svc_id).unwrap();
        assert!(!crate::local_assets::load_rules(lib.prefix()).entries.iter().any(|e| e.id == svc_id));
        let idx = crate::local_assets::load_index(lib.prefix());
        assert!(idx.volumes.values().all(|v| !v.matches.contains_key(svc_id)));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn install_service_resolves_cached_bindings_before_start_and_keeps_unbound_stopped() {
        let dir = temp("svc-install-bindings");
        let (lib, units) = library(&dir);
        units.lock().unwrap().run_exec_start_pre = true;

        // 1) Pre-indexed local asset exists in `asset-index.json` BEFORE service installation:
        //    `install_service` must resolve the cached binding BEFORE writing the unit and
        //    running `ExecStartPre=+prepare-assets`, so the service starts cleanly!
        let cached_id = "dev.example.cachedsvc";
        let storage = dir.join("tf2");
        let model_dir = storage.join("cached-models");
        fs::create_dir_all(&model_dir).unwrap();
        fs::write(model_dir.join("cached-svc-anchor.bin"), b"WEIGHTS").unwrap();

        let store_rules = crate::local_assets::AssetRulesFile {
            schema: crate::local_assets::RULES_SCHEMA_VERSION,
            updated_at: "2026-12-17T00:00:00Z".into(),
            entries: vec![crate::local_assets::AssetRuleEntry {
                source: crate::local_assets::AssetRuleSource::External,
                repo: "github.com/gizlet/cachedsvc".into(),
                id: cached_id.into(),
                name: "Cached Service".into(),
                names: BTreeMap::new(),
                asset: "models".into(),
                kind: apps::AssetKind::Dir,
                mount: "models".into(),
                required: true,
                download: false,
                detect: vec![apps::DetectRule {
                    files: vec!["cached-svc-anchor.bin".into()],
                    ..apps::DetectRule::default()
                }],
            }],
        };
        let mounted = crate::local_assets::MountedVolumes::detect();
        crate::local_assets::scan_roots(&lib, &store_rules, std::slice::from_ref(&storage), &mounted).unwrap();

        let cached_manifest = serde_json::json!({
            "schema": 5, "kind": "service", "id": cached_id, "name": "Cached Service",
            "version": "1.0.0", "runtime": 1, "target": apps::device_target(), "tier": "lite",
            "entry": "bin/hello", "settings": "bin/hello",
            "assets": [{
                "name": "models", "kind": "dir", "mount": "models",
                "download": false, "required": true,
                "detect": [{ "files": ["cached-svc-anchor.bin"] }]
            }]
        });
        let cached_pkg = package(&dir, &cached_manifest.to_string(), &[]);
        lib.install(&cached_pkg).expect("service with cached asset match must install and start cleanly");
        let svc = lib.service(cached_id).unwrap();
        assert_eq!(svc.state, State::Running);
        assert!(svc.boot);
        let canon_model_dir = fs::canonicalize(&model_dir).unwrap();
        let unit_text = units.lock().unwrap().text.get(&unit(cached_id)).cloned().unwrap();
        assert!(
            unit_text.contains(&format!(
                "BindReadOnlyPaths={}:{}",
                canon_model_dir.display(),
                lib.services_dir().join(cached_id).join("models").display()
            )),
            "unit written during install must include resolved BindReadOnlyPaths:\n{unit_text}"
        );

        // 2) Service with required local asset NOT yet bound or cached:
        //    `install_service` must leave it installed & registered in a stopped state (NOT roll back!),
        //    then manual bind + `start_service` succeeds cleanly!
        let unbound_id = "dev.example.unboundsvc";
        let unbound_manifest = serde_json::json!({
            "schema": 5, "kind": "service", "id": unbound_id, "name": "Unbound Service",
            "version": "1.0.0", "runtime": 1, "target": apps::device_target(), "tier": "lite",
            "entry": "bin/hello", "settings": "bin/hello",
            "assets": [{
                "name": "models", "kind": "dir", "mount": "models",
                "download": false, "required": true
            }]
        });
        let unbound_pkg = package(&dir, &unbound_manifest.to_string(), &[]);
        lib.install(&unbound_pkg).expect("service awaiting manual local asset binding must install without rollback");
        assert_eq!(leftovers(&lib), 0);
        let stopped = lib.service(unbound_id).unwrap();
        assert_eq!(stopped.state, State::Stopped, "service missing required local asset must stay stopped");
        assert!(!stopped.boot, "service missing required local asset must not auto-enable before binding");
        assert!(units.lock().unwrap().text.contains_key(&unit(unbound_id)), "unit must still be registered");

        // Starting before binding fails cleanly via `ExecStartPre=+prepare-assets`.
        assert!(lib.start_service(unbound_id).is_err());

        // Binding manually refreshes the unit and allows `start_service` to succeed!
        crate::local_assets::manual_bind(&lib, unbound_id, "models", &model_dir, &mounted).unwrap();
        let running = lib.start_service(unbound_id).expect("service must start cleanly once bound");
        assert_eq!(running.state, State::Running);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn systemd_bind_paths_escape_percent_specifiers() {
        let mounts = ServiceAssetMounts {
            bind_ro: vec![
                ServiceBindMount {
                    source: PathBuf::from("/media/tf2/pack%v/%h/raw%%1"),
                    target: PathBuf::from("/data/device/packages/services/dev.example.clock/data"),
                    optional: false,
                },
                ServiceBindMount {
                    source: PathBuf::from("/media/tf2/My %i Pack/rom:100%.bin"),
                    target: PathBuf::from("/data/device/packages/services/dev.example.clock/rom.bin"),
                    optional: true,
                },
            ],
            has_local_assets: true,
            has_root_overlay: false,
        };
        let unit_text = unit_file_with_assets(A, "/usr/bin/gizlet", "/data", true, &[], &mounts).unwrap();
        assert!(
            unit_text.lines().any(|l| l == "BindReadOnlyPaths=/media/tf2/pack%%v/%%h/raw%%%%1:/data/device/packages/services/dev.example.clock/data"),
            "expected escaped %%v, %%h, and %%%% in:\n{unit_text}"
        );
        assert!(
            unit_text.lines().any(|l| l == "BindReadOnlyPaths=\"-/media/tf2/My %%i Pack/rom\\:100%%.bin:/data/device/packages/services/dev.example.clock/rom.bin\""),
            "expected quoted escaped %%i and %% in:\n{unit_text}"
        );
    }

    #[test]
    fn service_overlay_view_overrides_gizlet_service_dir_for_daemon_and_settings() {
        let dir = temp("svc-overlay-env");
        let (lib, _units) = library(&dir);
        lib.install(&service(&dir, A, "0.1.0")).unwrap();
        let package = lib.find_service(A).unwrap();
        let runtime = dir.join("runtime");
        let overlay = PathBuf::from("/run/gizlet-app-view").join(A);

        let envs_of = |cmd: &Command| -> BTreeMap<String, Option<String>> {
            cmd.get_envs()
                .map(|(k, v)| (k.to_string_lossy().into_owned(), v.map(|v| v.to_string_lossy().into_owned())))
                .collect()
        };

        // Without overlay (`effective_app_dir == package.dir`): GIZLET_SERVICE_DIR stays `package.dir`.
        let mut daemon = lib.service_command(&package, &package.entry(), &runtime).unwrap();
        apply_service_overlay_dir(&mut daemon, &package.dir, &package.dir, true);
        let d_env = envs_of(&daemon);
        assert_eq!(d_env["GIZLET_SERVICE_DIR"].as_deref(), Some(package.dir.to_str().unwrap()));
        assert!(!d_env.contains_key("GIZLET_APP_DIR"));
        assert_eq!(daemon.get_current_dir(), Some(package.dir.as_path()));

        let mut settings = lib.settings_command(&package, "en", false, &[], None).unwrap();
        apply_service_overlay_dir(&mut settings, &package.dir, &package.dir, false);
        let s_env = envs_of(&settings);
        assert_eq!(s_env["GIZLET_SERVICE_DIR"].as_deref(), Some(package.dir.to_str().unwrap()));
        assert!(!s_env.contains_key("GIZLET_APP_DIR"));

        // With overlay (`effective_app_dir == /run/gizlet-app-view/<id>`): BOTH daemon and settings
        // get `GIZLET_SERVICE_DIR` and `GIZLET_APP_DIR` pointing at the overlay view!
        apply_service_overlay_dir(&mut daemon, &package.dir, &overlay, true);
        let d_ov = envs_of(&daemon);
        assert_eq!(d_ov["GIZLET_SERVICE_DIR"].as_deref(), Some(overlay.to_str().unwrap()));
        assert_eq!(d_ov["GIZLET_APP_DIR"].as_deref(), Some(overlay.to_str().unwrap()));
        assert_eq!(daemon.get_current_dir(), Some(overlay.as_path()));

        apply_service_overlay_dir(&mut settings, &package.dir, &overlay, false);
        let s_ov = envs_of(&settings);
        assert_eq!(s_ov["GIZLET_SERVICE_DIR"].as_deref(), Some(overlay.to_str().unwrap()));
        assert_eq!(s_ov["GIZLET_APP_DIR"].as_deref(), Some(overlay.to_str().unwrap()));
        assert_eq!(settings.get_current_dir(), Some(package.dir.as_path()));

        let _ = fs::remove_dir_all(&dir);
    }
}
