//! The host proxy: what an app may ask of the root side beyond `gizlet`'s commands, as far as its
//! profile granted it (see [`gizlet_packages::permissions`]).
//!
//! When `gizlet run` starts an app that gets any permission, or a launcher being tried out, it
//! listens on a Unix socket of the app's own, `/run/gizlet/host/<hash>.sock` (0600, the app's
//! user's; `<hash>-<pid>.sock` while another run of it listens), and names it in `GIZLET_HOST_SOCK`. Every connection's peer must be that user
//! (`SO_PEERCRED`). The protocol is JSON lines, each at most 256 KiB:
//!
//! - on connecting the app gets `{"type":"hello",...}`: the protocol's version, how the app runs,
//!   kids mode, what it may do (`capabilities`), the profile's preferences, and how the app the
//!   launcher started last ended (`return_context`);
//! - each request `{"id":N,"method":"apps.list","params":{...}}` is answered
//!   `{"id":N,"ok":true,"result":{...}}` or `{"id":N,"ok":false,"error":{"code":"...","message":"..."}}`;
//!   [`call`] lists the methods and the permission each needs;
//! - events come as `{"type":"event","event":"...","data":{...}}`: `status.changed`,
//!   `downloads.changed` and `now_playing.changed` with `status.read`, and `session.handoff` when
//!   the screen is about to go to another program.
//!
//! An app that asks for another program (`apps.launch`, `apps.resume`, `system.open`) gets
//! `{"handoff":"exit_to_run"}` and is expected to save and quit: the session then starts what it
//! asked for, and the launcher again after it (see [`crate::handoff`]). While the profile's
//! launcher runs, `gizlet start`, Remote Connection and the FN menu's 打开 ask it for apps the same
//! way. Whoever asked, the app gets [`crate::handoff::HANDOFF_GRACE`] to quit before it is ended.
//!
//! `gizlet host COMMAND --json` asks the same through the app's broker (`GIZLET_BROKER`) for
//! programs that do not speak the socket ([`command`]); `gizlet host mock` serves the protocol on
//! a computer with made-up apps, for building a launcher there ([`mock`]).

pub mod assets_store;
pub mod device;
pub mod files;
pub mod mock;
pub(crate) mod removable;

use crate::handoff::{LauncherMode, ReturnContext, SystemTarget, Target};
use crate::system_ui::proto::Command;
use gizlet_packages::permissions::{self, Grants, Mode, Permission};
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// The socket's path, in the app's environment.
pub const HOST_SOCK_ENV: &str = "GIZLET_HOST_SOCK";
/// How the broker tells `gizlet host` the mode the app runs in.
pub const MODE_ENV: &str = "GIZLET_HOST_MODE";
/// Root-only 0600 JSON file carrying the caller's launch arguments to `gizlet host` without hitting `MAX_ARG_STRLEN`.
pub const ARGS_FILE_ENV: &str = "GIZLET_HOST_ARGS_FILE";
/// Where the sockets are: root's, 0711, so each app reaches only its own by name.
const DIR: &str = "/run/gizlet/host";
/// The protocol's version in `hello`.
pub const VERSION: u32 = 1;
/// The longest line either side sends.
pub const LINE_MAX: usize = 256 << 10;
/// How often the proxy looks for requests and changes while the app runs.
const TICK: Duration = Duration::from_millis(250);
/// How often status is read for `status.changed`, and downloads while none is active.
const STATUS_EVERY: Duration = Duration::from_secs(2);
/// How often downloads are read while one is active.
const DOWNLOADS_ACTIVE_EVERY: Duration = Duration::from_millis(500);

/// The error codes of `error.code`.
pub mod code {
    pub const PERMISSION_DENIED: &str = "permission_denied";
    pub const KIDS_MODE_BLOCKED: &str = "kids_mode_blocked";
    pub const INVALID_PARAMS: &str = "invalid_params";
    pub const NOT_FOUND: &str = "not_found";
    pub const ASSETS_MISSING: &str = "assets_missing";
    pub const ASSETS_OFFLINE: &str = "assets_offline";
    pub const USER_CANCELLED: &str = "user_cancelled";
    /// The package is running.
    pub const BUSY: &str = "busy";
    pub const SPACE_EXHAUSTED: &str = "space_exhausted";
    pub const TOO_LARGE: &str = "too_large";
    pub const IO_ERROR: &str = "io_error";
    pub const INTERNAL: &str = "internal";
}

/// A request refused or failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    pub code: &'static str,
    pub message: String,
    /// The permission it needed, for `permission_denied`.
    pub permission: Option<&'static str>,
}

impl Error {
    pub fn new(code: &'static str, message: impl Into<String>) -> Error {
        Error { code, message: message.into(), permission: None }
    }

    pub fn denied(permission: Permission) -> Error {
        Error {
            code: code::PERMISSION_DENIED,
            message: format!("permission {} is not granted", permission.id()),
            permission: Some(permission.id()),
        }
    }

    pub fn kids(message: impl Into<String>) -> Error {
        Error::new(code::KIDS_MODE_BLOCKED, message)
    }

    pub fn invalid(message: impl Into<String>) -> Error {
        Error::new(code::INVALID_PARAMS, message)
    }

    pub fn not_found(message: impl Into<String>) -> Error {
        Error::new(code::NOT_FOUND, message)
    }

    pub fn io(message: impl Into<String>) -> Error {
        Error::new(code::IO_ERROR, message)
    }

    pub fn to_json(&self) -> Value {
        let mut error = json!({ "code": self.code, "message": self.message });
        if let Some(permission) = self.permission {
            error["permission"] = permission.into();
        }
        error
    }
}

/// Who asks and what they get, worked out by root from the files only root writes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ctx {
    pub app_id: String,
    pub mode: Mode,
    /// CLI arguments the running app was started with, preserved when pushing `Target::App` onto the return stack.
    pub args: Vec<String>,
    pub desktop_session: Option<gizlet_packages::apps::DesktopSession>,
    pub kids: bool,
    pub profile_id: String,
    pub profile_dir: PathBuf,
    /// The interface's language as apps get it (`GIZLET_LANG`): `en` or `zh-CN`.
    pub lang: String,
    /// What it gets.
    pub effective: BTreeSet<Permission>,
    /// What it would get outside kids mode, so a refusal says which applies.
    pub without_kids: BTreeSet<Permission>,
}

impl Ctx {
    /// The app of `manifest`, run as `mode` in the current profile of `prefix`.
    pub fn resolve(prefix: &Path, manifest: &gizlet_packages::apps::Manifest, mode: Mode, lang: &str) -> Result<Ctx, String> {
        let context = permissions::Context::resolve(prefix, manifest, mode)?;
        let declared = if manifest.kind() == gizlet_packages::apps::Kind::App { permissions::parse_all(&manifest.permissions) } else { Vec::new() };
        let grants = Grants::load(&Grants::path(&context.profile_dir));
        let without_kids = permissions::effective(&declared, &grants.granted(&manifest.id), mode, false);
        Ok(Ctx {
            app_id: manifest.id.clone(),
            mode,
            args: Vec::new(),
            desktop_session: manifest.desktop_session,
            kids: context.kids,
            profile_id: context.profile_id,
            profile_dir: context.profile_dir,
            lang: lang.to_string(),
            effective: context.effective,
            without_kids,
        })
    }

    /// Refuses unless it gets `permission`: kids mode, or not granted.
    pub fn need(&self, permission: Permission) -> Result<(), Error> {
        if self.effective.contains(&permission) {
            Ok(())
        } else if self.kids && self.without_kids.contains(&permission) {
            Err(Error::kids(format!("{} is off in kids mode", permission.id())))
        } else {
            Err(Error::denied(permission))
        }
    }

    pub fn capabilities(&self) -> Vec<&'static str> {
        self.effective.iter().map(|p| p.id()).collect()
    }

    /// The program it is, as the session starts it again after the app or page it hands off to.
    pub(crate) fn as_target(&self) -> Target {
        match self.mode {
            Mode::Launcher => Target::Launcher { id: self.app_id.clone(), mode: LauncherMode::Launcher },
            Mode::Preview => Target::Launcher { id: self.app_id.clone(), mode: LauncherMode::Preview },
            Mode::App => Target::App { id: self.app_id.clone(), args: self.args.clone() },
        }
    }
}

/// A removable or user storage volume the proxy may reach for `fs.external`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Volume {
    pub id: String,
    pub mount: PathBuf,
    /// Optional root-only RW mountpoint (e.g. `/run/gizlet/tf1-rw/mnt` for `/media/tf1`).
    /// When set, `fs.external` mutations execute against `rw_mount` while listings continue
    /// reporting `mount`.
    pub rw_mount: Option<PathBuf>,
    /// Top-level directory names protected against `fs.external` mutations (case-insensitive,
    /// e.g. `["apps"]` on `/media/tf1`; apps must be managed via `packages.manage`).
    pub protected_dirs: Vec<String>,
    /// Marks the volume read-only even on filesystems without `ST_RDONLY` (e.g. in tests).
    /// On mounted filesystems, `fstatvfs` `ST_RDONLY` also marks a volume read-only.
    pub read_only: bool,
}

impl Volume {
    pub fn new(id: impl Into<String>, mount: PathBuf) -> Self {
        Self { id: id.into(), mount, rw_mount: None, protected_dirs: Vec::new(), read_only: false }
    }

    pub fn read_only(id: impl Into<String>, mount: PathBuf) -> Self {
        Self { read_only: true, ..Self::new(id, mount) }
    }

    pub fn write_mount(&self) -> &Path {
        self.rw_mount.as_deref().unwrap_or(&self.mount)
    }

    pub fn is_protected_path(&self, parts: &[String]) -> bool {
        let Some(first) = parts.first() else {
            return false;
        };
        // Linux exFAT/FAT strip trailing periods (and FAT/Windows tools strip trailing
        // whitespace) when resolving names, so `apps.`, `APPS..`, or `apps .` can alias `apps`.
        let normalized = first.trim_end_matches(|c: char| c == '.' || c.is_whitespace());
        self.protected_dirs.iter().any(|p| {
            first.eq_ignore_ascii_case(p)
                || normalized.eq_ignore_ascii_case(p)
                || normalized.to_lowercase() == p.to_lowercase()
        })
    }
}

/// What the proxy does things with: the device, or stand-ins on a computer and in tests.
pub trait Backend: Send + Sync {
    /// Every installed app and service as `AppMeta` objects (`id`, `kind`, ...), the caller's own included.
    fn apps(&self, ctx: &Ctx) -> Vec<Value>;
    /// One package with its current playability, including at the time of launch.
    fn app(&self, ctx: &Ctx, id: &str) -> Option<Value> {
        self.apps(ctx).into_iter().find(|app| app["id"] == id)
    }
    /// Whether the current profile may open `id`: always outside kids mode.
    fn allowed(&self, ctx: &Ctx, id: &str) -> bool;
    /// The profile's name and Launcher preferences, for `hello`.
    fn profile(&self, ctx: &Ctx) -> Value;
    /// How the last app the launcher started ended.
    fn return_context(&self) -> Option<ReturnContext>;
    /// What comes back after the program now running, as the session was told.
    fn return_to(&self) -> Option<Target>;
    /// Asks the session for `next`, then `return_to` (kept as it is without one).
    fn handoff(&self, next: Target, return_to: Option<Target>) -> Result<(), Error>;
    /// The app the system UI service keeps in the background.
    fn backgrounded(&self) -> Option<String>;
    /// Battery, network, Bluetooth, sound and backlight.
    fn status(&self) -> Value;
    /// The current media session, playing or paused, or none.
    fn now_playing(&self) -> Option<Value>;
    /// A newer `now_playing` once it changed since the last look.
    fn now_playing_changed(&self) -> Option<Option<Value>>;
    /// The Store's queue, as `DownloadJob` objects.
    fn downloads(&self) -> Vec<Value>;
    fn set_volume(&self, percent: u8) -> Result<u8, Error>;
    fn set_muted(&self, muted: bool) -> Result<bool, Error>;
    fn set_brightness(&self, percent: u8) -> Result<u8, Error>;
    fn media_command(&self, id: &str, command: Command) -> Result<(), Error>;
    fn media_volume(&self, id: &str, percent: u8) -> Result<u8, Error>;
    fn cancel_download(&self, id: &str) -> Result<(), Error>;
    fn sleep(&self) -> Result<(), Error>;
    /// The removable volumes mounted now.
    fn volumes(&self) -> Vec<Volume>;
    /// The public listing for this session, including any ejectable attachments.
    fn external_volumes(&self, _ctx: &Ctx) -> Result<Vec<Value>, Error> {
        Ok(files::volumes(&self.volumes()))
    }
    fn eject(&self, _volume: &str, _token: &str) -> Result<(), Error> {
        Err(Error::not_found("no ejectable volume"))
    }
    /// The profile's home folder (`/home`).
    fn home(&self) -> PathBuf;
    /// Where `id`'s saves are in the current profile, and the user that owns them.
    fn saves(&self, ctx: &Ctx, id: &str) -> Result<(PathBuf, u32), Error>;
    /// Asks the person on the overlay.
    fn confirm(&self, ctx: &Ctx, request: crate::confirm::InstallRequest) -> crate::confirm::HostAnswer;
    /// Asks the person to confirm a `store.install` batch: uses `/dev/gizlet-osd` when available
    /// or defers `items` to the built-in Launcher queue and returns `HostAnswer::Deferred`.
    fn confirm_store_install(
        &self,
        ctx: &Ctx,
        request: crate::confirm::InstallRequest,
        _items: &[crate::confirm::InstallItem],
    ) -> crate::confirm::HostAnswer {
        self.confirm(ctx, request)
    }
    /// Storage use: the data partition and each app's and runtime's size.
    fn storage(&self) -> Value;
    /// A folder of its own for files being installed, which only root reaches.
    fn staging(&self) -> PathBuf;
    /// Installs the package `file`; its ID and version.
    fn install_local(&self, file: &Path) -> Result<(String, String), Error>;
    /// Uninstalls the app `id`; the runtimes that went with it.
    fn uninstall(&self, id: &str) -> Result<Vec<String>, Error>;
    /// `id` runs now.
    fn in_use(&self, id: &str) -> bool;
    /// Keeps `id` from starting until the guard it gives is dropped, or says it runs: its saves are
    /// about to change, and an app holding them would write its own back. On the device this is the
    /// lock an install takes, which every process honours.
    fn exclude_runs(&self, id: &str) -> Result<Option<gizlet_base::FileLock>, Error> {
        if self.in_use(id) {
            Err(Error::new(code::BUSY, format!("{id} is running; quit it first")))
        } else {
            Ok(None)
        }
    }
    /// The installed package `id`'s size on disk.
    fn package_size(&self, id: &str) -> u64;
    /// The calling app's own read-only package directory (for `assets.scan` relative `rules_path`).
    fn app_dir(&self, ctx: &Ctx) -> Result<PathBuf, Error>;
    /// Currently mounted removable/user volumes and their L1 `VolumeFileIndex` status (`assets.volumes`).
    fn assets_volumes(&self) -> Result<Vec<gizlet_packages::local_assets::StatelessVolumeStatus>, Error>;
    /// Refreshes L1 `VolumeFileIndex` without mutating L2/L3 (`assets.refresh_index`).
    fn assets_refresh_index(
        &self,
        volume: Option<&str>,
        mode: gizlet_packages::local_assets::ScanMode,
    ) -> Result<gizlet_packages::local_assets::RefreshIndexSummary, Error>;
    /// Stateless in-memory rule matching against cached L1 `VolumeFileIndex` (`assets.scan`).
    fn assets_scan(
        &self,
        entries: &[gizlet_packages::local_assets::AssetRuleEntry],
        volume: Option<&str>,
        mode: gizlet_packages::local_assets::ScanMode,
    ) -> Result<gizlet_packages::local_assets::StatelessScanResult, Error>;
    /// Resolves one Store repository key for `store.install`.
    fn resolve_store_install(
        &self,
        ctx: &Ctx,
        repo: &str,
        channel: Option<gizlet_packages::store::Channel>,
    ) -> Result<StoreInstallResolution, Error>;
    /// Enqueues confirmed Store app installs sequentially into `store_jobs`, returning queued repo keys.
    fn enqueue_store_installs(&self, items: &[ResolvedStoreInstall]) -> Result<Vec<String>, Error>;
}

/// One resolved Store app install ready for user confirmation and `store_jobs` enqueue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedStoreInstall {
    pub repo: String,
    pub id: String,
    pub name: String,
    pub kind: gizlet_packages::apps::Kind,
    pub version: String,
    pub channel: gizlet_packages::store::Channel,
    pub size_bytes: u64,
    /// Missing or outdated runtime dependencies `(id, size_bytes)` required by this package.
    pub runtimes: Vec<(String, u64)>,
}

/// Outcome of resolving one repo key for `store.install`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StoreInstallResolution {
    AlreadyInstalled,
    Ready(ResolvedStoreInstall),
    /// Repo resolved to a runtime or non-app kind (rejected directly).
    DisallowedKind(String),
    /// Repo could not be resolved (e.g. not found or incomplete metadata).
    Unavailable(String),
}

/// The permission each method needs.
pub const METHODS: [(&str, Permission); 33] = [
    ("apps.list", Permission::AppsRead),
    ("apps.get", Permission::AppsRead),
    ("apps.launch", Permission::AppsLaunch),
    ("apps.resume", Permission::AppsLaunch),
    ("status.get", Permission::StatusRead),
    ("downloads.list", Permission::StatusRead),
    ("system.open", Permission::SystemOpen),
    ("device.set_volume", Permission::DeviceControl),
    ("device.set_muted", Permission::DeviceControl),
    ("device.set_brightness", Permission::DeviceControl),
    ("media.command", Permission::DeviceControl),
    ("media.set_volume", Permission::DeviceControl),
    ("downloads.cancel", Permission::DeviceControl),
    ("power.sleep", Permission::DeviceControl),
    ("fs.external.volumes", Permission::FsExternal),
    ("fs.external.eject", Permission::FsExternal),
    ("fs.external.ls", Permission::FsExternal),
    ("fs.external.stat", Permission::FsExternal),
    ("fs.external.mkdir", Permission::FsExternal),
    ("fs.external.copy", Permission::FsExternal),
    ("fs.external.move", Permission::FsExternal),
    ("fs.external.rm", Permission::FsExternal),
    ("saves.list", Permission::SavesManage),
    ("saves.export", Permission::SavesManage),
    ("saves.import", Permission::SavesManage),
    ("saves.clear", Permission::SavesManage),
    ("packages.storage", Permission::PackagesManage),
    ("packages.install_local", Permission::PackagesManage),
    ("packages.uninstall", Permission::PackagesManage),
    ("assets.volumes", Permission::AssetsScan),
    ("assets.refresh_index", Permission::AssetsScan),
    ("assets.scan", Permission::AssetsScan),
    ("store.install", Permission::StoreInstall),
];

/// The `hello` the app gets first.
pub fn hello(ctx: &Ctx, backend: &dyn Backend) -> Value {
    let return_context = if ctx.mode.is_launcher()
        || ctx.has(Permission::AppsRead)
        || ctx.has(Permission::AppsLaunch)
    {
        backend.return_context()
    } else {
        None
    };
    json!({
        "type": "hello",
        "version": VERSION,
        "mode": ctx.mode.as_str(),
        "kids_mode": ctx.kids,
        "capabilities": ctx.capabilities(),
        "profile": backend.profile(ctx),
        "return_context": return_context,
    })
}

/// The params object, refusing keys outside `allowed`: nothing a client sends is ignored.
fn object<'a>(params: &'a Value, allowed: &[&str]) -> Result<std::borrow::Cow<'a, Map<String, Value>>, Error> {
    let map = match params {
        Value::Null => return Ok(std::borrow::Cow::Owned(Map::new())),
        Value::Object(map) => map,
        _ => return Err(Error::invalid("params must be an object")),
    };
    if let Some(key) = map.keys().find(|key| !allowed.contains(&key.as_str())) {
        return Err(Error::invalid(format!("unknown parameter {key:?}")));
    }
    Ok(std::borrow::Cow::Borrowed(map))
}

fn string<'a>(map: &'a Map<String, Value>, key: &str) -> Result<&'a str, Error> {
    map.get(key).and_then(Value::as_str).ok_or_else(|| Error::invalid(format!("{key} must be a string")))
}

fn flag(map: &Map<String, Value>, key: &str) -> Result<bool, Error> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(Error::invalid(format!("{key} must be true or false"))),
    }
}

/// Optional `"return"` parameter for handoff methods (defaults to `true`: push the caller onto the
/// return stack). Launchers cannot pass `false`; they use `system.open("home")` to leave home.
fn return_flag(ctx: &Ctx, map: &Map<String, Value>) -> Result<bool, Error> {
    let want = match map.get("return") {
        None | Some(Value::Null) => true,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err(Error::invalid("return must be true or false")),
    };
    if !want && ctx.mode.is_launcher() {
        return Err(Error::invalid("return: false is only allowed in app mode"));
    }
    Ok(want)
}

fn percent(map: &Map<String, Value>, key: &str, min: u8, max: u8) -> Result<u8, Error> {
    match map.get(key).and_then(Value::as_u64) {
        Some(n) if n >= u64::from(min) && n <= u64::from(max) => Ok(n as u8),
        _ => Err(Error::invalid(format!("{key} must be a whole number from {min} to {max}"))),
    }
}

fn app_id<'a>(map: &'a Map<String, Value>, key: &str) -> Result<&'a str, Error> {
    let id = string(map, key)?;
    if gizlet_base::names::is_valid_id(id) {
        Ok(id)
    } else {
        Err(Error::invalid(format!("{key} {id:?} is not an app ID")))
    }
}

/// The installed app or service `id` as the caller may see it.
fn find_app(ctx: &Ctx, backend: &dyn Backend, id: &str) -> Result<Value, Error> {
    match backend.app(ctx, id) {
        Some(app) if backend.allowed(ctx, id) => Ok(app),
        _ => Err(Error::not_found(format!("{id} is not installed"))),
    }
}

/// Answers `method` with `params` for `ctx`'s app, or says why not.
pub fn call(ctx: &Ctx, backend: &dyn Backend, method: &str, params: &Value) -> Result<Value, Error> {
    if method == "hello" {
        object(params, &[])?;
        return Ok(hello(ctx, backend));
    }
    let Some(&(_, permission)) = METHODS.iter().find(|(name, _)| *name == method) else {
        return Err(Error::invalid(format!("unknown method {method:?}")));
    };
    ctx.need(permission)?;
    removable::check_method(ctx, method)?;
    // Outside its permission, kids mode keeps some methods to itself.
    if ctx.kids && matches!(method, "media.command" | "media.set_volume" | "downloads.cancel") {
        return Err(Error::kids(format!("{method} is off in kids mode")));
    }
    match method {
        "apps.list" => {
            let p = object(params, &["include_services", "include_self"])?;
            let (services, own) = (flag(&p, "include_services")?, flag(&p, "include_self")?);
            let apps: Vec<Value> = backend
                .apps(ctx)
                .into_iter()
                .filter(|app| services || app["kind"] == "app")
                .filter(|app| own || app["id"] != ctx.app_id.as_str())
                .filter(|app| app["id"].as_str().is_some_and(|id| backend.allowed(ctx, id)))
                .collect();
            Ok(json!({ "apps": apps }))
        }
        "apps.get" => {
            let p = object(params, &["id"])?;
            Ok(json!({ "app": find_app(ctx, backend, app_id(&p, "id")?)? }))
        }
        "apps.launch" => {
            let p = object(params, &["id", "args", "return"])?;
            let id = app_id(&p, "id")?;
            let want_return = return_flag(ctx, &p)?;
            let args: Vec<String> = match p.get("args") {
                None | Some(Value::Null) => Vec::new(),
                Some(Value::Array(list)) if list.len() <= 64 => list
                    .iter()
                    .map(|a| a.as_str().filter(|a| a.len() <= 4096 && !a.contains('\0')).map(str::to_string))
                    .collect::<Option<_>>()
                    .ok_or_else(|| Error::invalid("args must be up to 64 strings"))?,
                Some(_) => return Err(Error::invalid("args must be up to 64 strings")),
            };
            if id == ctx.app_id {
                return Err(Error::invalid("an app does not launch itself"));
            }
            let app = find_app(ctx, backend, id).map_err(|e| if ctx.kids { Error::kids(format!("{id} is not allowed in kids mode")) } else { e })?;
            match app["playability"].as_str() {
                Some("missing") => return Err(Error::new(code::ASSETS_MISSING, "required app data is missing")),
                Some("offline") => return Err(Error::new(code::ASSETS_OFFLINE, "storage for required app data is offline")),
                _ => {}
            }
            backend.handoff(Target::App { id: id.into(), args }, want_return.then(|| ctx.as_target()))?;
            Ok(json!({ "handoff": "exit_to_run" }))
        }
        "apps.resume" => {
            let p = object(params, &["id", "return"])?;
            let id = app_id(&p, "id")?;
            let want_return = return_flag(ctx, &p)?;
            if backend.backgrounded().as_deref() != Some(id) {
                return Err(Error::not_found(format!("{id} is not playing in the background")));
            }
            find_app(ctx, backend, id)?;
            backend.handoff(Target::App { id: id.into(), args: Vec::new() }, want_return.then(|| ctx.as_target()))?;
            Ok(json!({ "handoff": "exit_to_resume" }))
        }
        "status.get" => {
            object(params, &[])?;
            let mut status = backend.status();
            status["now_playing"] = if ctx.kids { Value::Null } else { backend.now_playing().unwrap_or(Value::Null) };
            Ok(status)
        }
        "downloads.list" => {
            object(params, &[])?;
            Ok(json!({ "jobs": backend.downloads() }))
        }
        "system.open" => {
            let p = object(params, &["target", "return"])?;
            let target = string(&p, "target")?;
            let want_return = return_flag(ctx, &p)?;
            let page = SystemTarget::parse(target)
                .filter(SystemTarget::app_openable)
                .ok_or_else(|| Error::invalid(format!("unknown system page {target:?}")))?;
            if ctx.kids && !page.kids_allowed() {
                return Err(Error::kids(format!("{target} is not open in kids mode")));
            }
            let push = (page != SystemTarget::Home && want_return).then(|| ctx.as_target());
            backend.handoff(Target::System { target: page.as_string() }, push)?;
            Ok(json!({ "handoff": "exit_to_system" }))
        }
        "device.set_volume" => {
            let p = object(params, &["percent"])?;
            Ok(json!({ "percent": backend.set_volume(percent(&p, "percent", 0, 100)?)? }))
        }
        "device.set_muted" => {
            let p = object(params, &["muted"])?;
            let muted = p.get("muted").and_then(Value::as_bool).ok_or_else(|| Error::invalid("muted must be true or false"))?;
            Ok(json!({ "muted": backend.set_muted(muted)? }))
        }
        "device.set_brightness" => {
            let p = object(params, &["percent"])?;
            Ok(json!({ "percent": backend.set_brightness(percent(&p, "percent", 5, 100)?)? }))
        }
        "media.command" => {
            let p = object(params, &["id", "command", "arg"])?;
            let id = app_id(&p, "id")?;
            let arg = p.get("arg").filter(|a| !a.is_null());
            let command = match (string(&p, "command")?, arg) {
                ("play", None) => Command::Play,
                ("pause", None) => Command::Pause,
                ("next", None) => Command::Next,
                ("previous", None) => Command::Previous,
                ("stop", None) => Command::Stop,
                ("seek", Some(at)) => Command::Seek(at.as_f64().filter(|s| s.is_finite() && *s >= 0.0).ok_or_else(|| Error::invalid("seek takes seconds from the start"))?),
                ("skipto", Some(at)) => Command::SkipTo(at.as_u64().ok_or_else(|| Error::invalid("skipto takes an item's index"))? as usize),
                (word, _) => return Err(Error::invalid(format!("{word:?} is not a media command with those params"))),
            };
            backend.media_command(id, command)?;
            Ok(json!({}))
        }
        "media.set_volume" => {
            let p = object(params, &["id", "percent"])?;
            let id = app_id(&p, "id")?;
            Ok(json!({ "percent": backend.media_volume(id, percent(&p, "percent", 0, 100)?)? }))
        }
        "downloads.cancel" => {
            let p = object(params, &["id"])?;
            backend.cancel_download(app_id(&p, "id")?)?;
            Ok(json!({}))
        }
        "power.sleep" => {
            object(params, &[])?;
            backend.sleep()?;
            Ok(json!({}))
        }
        "fs.external.volumes" => {
            object(params, &[])?;
            Ok(json!({ "volumes": backend.external_volumes(ctx)? }))
        }
        "fs.external.eject" => {
            let p = object(params, &["volume", "token"])?;
            backend.eject(string(&p, "volume")?, string(&p, "token")?)?;
            Ok(json!({ "safe_to_remove": true }))
        }
        "fs.external.ls" => {
            let p = object(params, &["volume", "path"])?;
            files::ls(&backend.volumes(), string(&p, "volume")?, string(&p, "path")?)
        }
        "fs.external.stat" => {
            let p = object(params, &["volume", "path"])?;
            files::stat(&backend.volumes(), string(&p, "volume")?, string(&p, "path")?)
        }
        "fs.external.mkdir" => {
            let p = object(params, &["volume", "path"])?;
            files::mkdir(&backend.volumes(), string(&p, "volume")?, string(&p, "path")?).map(|()| json!({}))
        }
        "fs.external.copy" | "fs.external.move" => {
            let p = object(params, &["volume", "to_volume", "from", "to", "overwrite"])?;
            let volume = string(&p, "volume")?;
            let to_volume = match p.get("to_volume") {
                None | Some(Value::Null) => volume,
                Some(Value::String(v)) => v.as_str(),
                Some(_) => return Err(Error::invalid("to_volume must be a string")),
            };
            let (from, to, overwrite) = (string(&p, "from")?, string(&p, "to")?, flag(&p, "overwrite")?);
            let moved = method == "fs.external.move";
            let journal = files::Journal::hold(backend.staging())?;
            files::transfer(&backend.volumes(), &journal, volume, from, to_volume, to, overwrite, moved).map(|()| json!({}))
        }
        "fs.external.rm" => {
            let p = object(params, &["volume", "path", "recursive"])?;
            files::rm(&backend.volumes(), string(&p, "volume")?, string(&p, "path")?, flag(&p, "recursive")?).map(|()| json!({}))
        }
        "saves.list" => {
            object(params, &[])?;
            files::saves_list(ctx, backend)
        }
        "saves.export" => {
            let p = object(params, &["app_id", "dest_in_home"])?;
            files::saves_export(ctx, backend, app_id(&p, "app_id")?, string(&p, "dest_in_home")?)
        }
        "saves.import" => {
            let p = object(params, &["app_id", "src_in_home"])?;
            files::saves_import(ctx, backend, app_id(&p, "app_id")?, string(&p, "src_in_home")?)
        }
        "saves.clear" => {
            let p = object(params, &["app_id"])?;
            files::saves_clear(ctx, backend, app_id(&p, "app_id")?)
        }
        "packages.storage" => {
            object(params, &[])?;
            Ok(backend.storage())
        }
        "packages.install_local" => {
            let p = object(params, &["source", "volume", "path"])?;
            let path = string(&p, "path")?;
            let source = match (string(&p, "source")?, p.get("volume").and_then(Value::as_str)) {
                ("home", None) => files::Source::Home,
                ("external", Some(volume)) => files::Source::External(volume),
                _ => return Err(Error::invalid("source is home, or external with a volume")),
            };
            files::install_local(ctx, backend, source, path)
        }
        "packages.uninstall" => {
            let p = object(params, &["id"])?;
            files::uninstall(ctx, backend, app_id(&p, "id")?)
        }
        "assets.volumes" => {
            object(params, &[])?;
            assets_store::assets_volumes(backend)
        }
        "assets.refresh_index" => {
            let p = object(params, &["volume", "mode"])?;
            assets_store::assets_refresh_index(backend, &p)
        }
        "assets.scan" => {
            let p = object(params, &["rules_path", "volume", "mode", "cursor", "limit"])?;
            assets_store::assets_scan(ctx, backend, &p)
        }
        "store.install" => {
            let p = object(params, &["repos", "channel"])?;
            assets_store::store_install(ctx, backend, &p)
        }
        _ => Err(Error::new(code::INTERNAL, format!("{method} has no handler"))),
    }
}

/// Answers one request line: `{"id":..,"method":..,"params":..}`.
pub fn answer(ctx: &Ctx, backend: &dyn Backend, line: &str) -> Value {
    let request: Value = match serde_json::from_str(line) {
        Ok(value @ Value::Object(_)) => value,
        _ => return json!({ "id": Value::Null, "ok": false, "error": Error::invalid("a request is a JSON object").to_json() }),
    };
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    if let Some(key) = request.as_object().and_then(|o| o.keys().find(|k| !matches!(k.as_str(), "id" | "method" | "params"))) {
        return json!({ "id": id, "ok": false, "error": Error::invalid(format!("unknown field {key:?}")).to_json() });
    }
    let Some(method) = request.get("method").and_then(Value::as_str) else {
        return json!({ "id": id, "ok": false, "error": Error::invalid("method must be a string").to_json() });
    };
    match call(ctx, backend, method, request.get("params").unwrap_or(&Value::Null)) {
        Ok(result) => json!({ "id": id, "ok": true, "result": result }),
        Err(error) => json!({ "id": id, "ok": false, "error": error.to_json() }),
    }
}

/// How long a client may take to take a line: one that does not has stopped reading, and is
/// dropped rather than let hold up the other clients, the status events or a handoff.
const WRITE_TIMEOUT: Duration = Duration::from_millis(250);

/// An app connected to the socket.
struct Client {
    stream: Mutex<UnixStream>,
    alive: AtomicBool,
}

impl Client {
    fn send(&self, message: &Value) {
        let Ok(mut line) = serde_json::to_vec(message) else { return };
        line.push(b'\n');
        if !self.alive.load(Ordering::SeqCst) {
            return;
        }
        let mut stream = self.stream.lock().unwrap_or_else(|e| e.into_inner());
        // Within WRITE_TIMEOUT or not at all: its reader ends too once it is shut.
        if stream.write_all(&line).is_err() {
            self.alive.store(false, Ordering::SeqCst);
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
    }
}

struct Shared {
    ctx: Ctx,
    backend: Arc<dyn Backend>,
    paths: crate::handoff::Paths,
    uid: u32,
    clients: Mutex<Vec<Arc<Client>>>,
    handoff_sent: AtomicBool,
    stop: AtomicBool,
    stop_wait: (Mutex<bool>, Condvar),
}

impl Shared {
    fn broadcast(&self, event: &str, data: Value) {
        let message = json!({ "type": "event", "event": event, "data": data });
        // Sent outside the list's lock: a client that stalls holds up only its own write.
        let clients: Vec<Arc<Client>> = {
            let mut clients = self.clients.lock().unwrap_or_else(|e| e.into_inner());
            clients.retain(|client| client.alive.load(Ordering::SeqCst));
            clients.clone()
        };
        for client in &clients {
            client.send(&message);
        }
    }

    /// Broadcasts `session.handoff` once as soon as `paths` carries a `next` target.
    /// Returns true whenever a handoff is pending so the watcher still arms `HANDOFF_GRACE`.
    fn notify_handoff(&self) -> bool {
        let Some(next) = self.paths.read_state().next else {
            return false;
        };
        if !self.handoff_sent.swap(true, Ordering::SeqCst) {
            self.broadcast(
                "session.handoff",
                json!({ "next": next, "grace_ms": crate::handoff::HANDOFF_GRACE.as_millis() as u64 }),
            );
        }
        true
    }

    fn has_clients(&self) -> bool {
        self.clients.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|c| c.alive.load(Ordering::SeqCst))
    }
}

/// What ends the app once the screen is to go elsewhere: the supervisor, or a stand-in in tests.
pub type Ender = Box<dyn Fn() + Send + Sync>;

/// Whether the app gets a socket: an app only once its profile granted it a permission; a
/// launcher always, even with every permission switched off, for its `hello` (the profile's
/// language, theme and buttons) and the `session.handoff` it saves and quits on; one tried out too.
pub fn listens(ctx: &Ctx) -> bool {
    ctx.mode.is_launcher() || !ctx.effective.is_empty()
}

/// The proxy of one run of an app: its socket, if any, and the watch for the screen going elsewhere.
pub struct HostBroker {
    path: Option<PathBuf>,
    listener: Option<UnixListener>,
    ino: Option<u64>,
    shared: Arc<Shared>,
    watcher: Option<std::thread::JoinHandle<()>>,
}

impl HostBroker {
    /// For `gizlet run` of `ctx`'s app as user `uid`: a socket in `/run/gizlet/host` when it
    /// [`listens`], and for every run the watch for the screen going elsewhere, which ends the app
    /// once a program asks for the screen. That may be one this app runs itself with `gizlet run`,
    /// whose own run ends it: this app is ended too, socket or not, so the session waiting for it
    /// goes on. For the profile's launcher, the watch takes `/run/gizlet-launch` as well.
    pub fn start(ctx: Ctx, backend: Arc<dyn Backend>, uid: u32, paths: crate::handoff::Paths) -> io::Result<HostBroker> {
        let ender: Ender = Box::new(crate::supervise::end_supervised);
        Self::start_in(Path::new(DIR), ctx, backend, uid, paths, ender)
    }

    /// [`HostBroker::start`] with the sockets in `dir`.
    pub fn start_in(dir: &Path, ctx: Ctx, backend: Arc<dyn Backend>, uid: u32, paths: crate::handoff::Paths, ender: Ender) -> io::Result<HostBroker> {
        if !listens(&ctx) {
            return Self::launch(dir, None, ctx, backend, uid, paths, ender);
        }
        // A path of the app's own, as its broker's: an app that went to the background reaches the
        // proxy again through the GIZLET_HOST_SOCK it started with once it comes forward. Another
        // run of the same app listening at once gets one with this run's PID.
        let name = crate::broker::socket_name(&ctx.app_id);
        let own = dir.join(format!("{name}.sock"));
        let path = if UnixStream::connect(&own).is_ok() { dir.join(format!("{name}-{}.sock", std::process::id())) } else { own };
        Self::launch(dir, Some(path), ctx, backend, uid, paths, ender)
    }

    /// Serves at `path` exactly, as `gizlet host mock` does; nothing is ended when the screen is
    /// asked for, as there is no session.
    pub fn serve_at(dir: &Path, path: &Path, ctx: Ctx, backend: Arc<dyn Backend>, uid: u32, paths: crate::handoff::Paths) -> io::Result<HostBroker> {
        let ender: Ender = Box::new(|| eprintln!("mock: the launcher would be ended now, had it not quit"));
        Self::launch(dir, Some(path.to_path_buf()), ctx, backend, uid, paths, ender)
    }

    fn launch(dir: &Path, path: Option<PathBuf>, ctx: Ctx, backend: Arc<dyn Backend>, uid: u32, paths: crate::handoff::Paths, ender: Ender) -> io::Result<HostBroker> {
        let shared = Arc::new(Shared {
            ctx,
            backend,
            paths: paths.clone(),
            uid,
            clients: Mutex::new(Vec::new()),
            handoff_sent: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            stop_wait: (Mutex::new(false), Condvar::new()),
        });
        let (path, listener, ino) = if let Some(path) = path {
            let listener = bind(dir, &path, uid)?;
            let ino = socket_ino(&path);
            let accepting = listener.try_clone()?;
            let serving = shared.clone();
            std::thread::Builder::new().name("host-accept".into()).spawn(move || accept(serving, accepting))?;
            (Some(path), Some(listener), ino)
        } else {
            (None, None, None)
        };
        let watching = shared.clone();
        let watcher = std::thread::Builder::new().name("host-watch".into()).spawn(move || watch(watching, paths, ender))?;
        Ok(HostBroker { path, listener, ino, shared, watcher: Some(watcher) })
    }

    /// The socket, for `GIZLET_HOST_SOCK`.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }
}

impl Drop for HostBroker {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        {
            let (lock, cvar) = &self.shared.stop_wait;
            let mut stopped = lock.lock().unwrap_or_else(|e| e.into_inner());
            *stopped = true;
            cvar.notify_all();
        }
        if let (Some(path), Some(_)) = (&self.path, self.ino) {
            if socket_ino(path) == self.ino {
                let _ = fs::remove_file(path);
            }
        }
        if let Some(listener) = &self.listener {
            // SAFETY: the listener's own descriptor; accept then fails and its thread ends.
            unsafe { libc::shutdown(listener.as_raw_fd(), libc::SHUT_RDWR) };
        }
        for client in self.shared.clients.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            let stream = client.stream.lock().unwrap_or_else(|e| e.into_inner());
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
        if let Some(watcher) = self.watcher.take() {
            let _ = watcher.join();
        }
    }
}

fn socket_ino(path: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    fs::symlink_metadata(path).ok().map(|m| m.ino())
}

/// Listens at `path` in `dir` (root's, 0711), the socket the user `uid`'s alone (0600).
fn bind(dir: &Path, path: &Path, uid: u32) -> io::Result<UnixListener> {
    let created = !dir.exists();
    fs::create_dir_all(dir)?;
    if gizlet_base::users::is_root() && fixes_dir(dir, created) {
        gizlet_base::ownership::fix_dir(dir, 0, 0, 0o711)?;
    }
    let _ = fs::remove_file(path);
    let listener = UnixListener::bind(path)?;
    if gizlet_base::users::is_root() {
        std::os::unix::fs::lchown(path, Some(uid), Some(uid))?;
    }
    gizlet_base::users::set_mode(path, 0o600)?;
    Ok(listener)
}

/// Whether [`bind`] makes `dir` root's and 0711: the device's own folder of sockets, or one made
/// for the socket just now. One that was there, as /tmp for `gizlet host mock`, keeps its owner
/// and mode.
fn fixes_dir(dir: &Path, created: bool) -> bool {
    created || dir == Path::new(DIR)
}

fn accept(shared: Arc<Shared>, listener: UnixListener) {
    for stream in listener.incoming() {
        if shared.stop.load(Ordering::SeqCst) {
            break;
        }
        match stream {
            Ok(stream) => {
                let shared = shared.clone();
                let _ = std::thread::Builder::new().name("host-client".into()).spawn(move || serve(shared, stream));
            }
            Err(e) if matches!(e.raw_os_error(), Some(libc::EINVAL) | Some(libc::EBADF)) => break,
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

/// One connection: its peer must be the app's user. It gets `hello`, then answers to its requests.
fn serve(shared: Arc<Shared>, stream: UnixStream) {
    let refuse = |stream: &UnixStream, message: String| {
        let mut line = serde_json::to_vec(&json!({ "type": "error", "error": Error::denied_peer(message).to_json() })).unwrap_or_default();
        line.push(b'\n');
        let _ = (&*stream).write_all(&line);
        let _ = stream.shutdown(std::net::Shutdown::Both);
    };
    match gizlet_base::users::peer_uid(&stream) {
        Ok(uid) if uid == shared.uid => {}
        Ok(uid) => return refuse(&stream, format!("user {uid} is not {}", shared.ctx.app_id)),
        Err(e) => return refuse(&stream, format!("cannot tell who asks: {e}")),
    }
    let Ok(writer) = stream.try_clone() else { return };
    // The socket's, so for both handles: writes give up, reads wait as long as the client likes.
    let _ = writer.set_write_timeout(Some(WRITE_TIMEOUT));
    let client = Arc::new(Client { stream: Mutex::new(writer), alive: AtomicBool::new(true) });
    client.send(&hello(&shared.ctx, shared.backend.as_ref()));
    shared.clients.lock().unwrap_or_else(|e| e.into_inner()).push(client.clone());
    let mut reader = BufReader::new(stream);
    let mut line = Vec::new();
    while client.alive.load(Ordering::SeqCst) && !shared.stop.load(Ordering::SeqCst) {
        line.clear();
        match (&mut reader).take(LINE_MAX as u64 + 1).read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) if line.len() > LINE_MAX => {
                client.send(&json!({ "id": Value::Null, "ok": false, "error": Error::invalid("a line longer than 256 KiB").to_json() }));
                break;
            }
            Ok(_) => {
                let text = String::from_utf8_lossy(&line);
                let text = text.trim();
                if text.is_empty() {
                    continue;
                }
                let reply = answer(&shared.ctx, shared.backend.as_ref(), text);
                if reply["ok"] == true && reply["result"]["handoff"].is_string() {
                    shared.notify_handoff();
                }
                client.send(&reply);
            }
        }
    }
    client.alive.store(false, Ordering::SeqCst);
    // Let go now, not at the next event: one that only asks and leaves keeps nothing open.
    shared.clients.lock().unwrap_or_else(|e| e.into_inner()).retain(|other| !Arc::ptr_eq(other, &client));
}

impl Error {
    fn denied_peer(message: String) -> Error {
        Error::new(code::PERMISSION_DENIED, message)
    }
}

/// While the app runs: requests for apps meant for the profile's launcher, the screen asked for by
/// anyone (the app ends [`crate::handoff::HANDOFF_GRACE`] later), and the status events.
fn watch(shared: Arc<Shared>, paths: crate::handoff::Paths, ender: Ender) {
    let ctx = &shared.ctx;
    let backend = shared.backend.as_ref();
    let status_events = ctx.has(Permission::StatusRead);
    let mut ending_at: Option<Instant> = None;
    let mut ended = false;
    let mut last_status: Option<Value> = None;
    let mut status_at = Instant::now() - STATUS_EVERY;
    let mut last_downloads: Option<Vec<Value>> = None;
    let mut downloads_at = Instant::now() - STATUS_EVERY;
    while !shared.stop.load(Ordering::SeqCst) {
        let now = Instant::now();
        // `gizlet start`, Remote Connection and the FN menu's 打开 ask the launcher on the screen, a
        // launcher being tried out too: either is the one `ActiveLauncher` names.
        if ctx.mode.is_launcher() && ending_at.is_none() {
            if let Some(id) = take_request(&paths) {
                let installed = backend.apps(ctx).iter().any(|app| app["id"] == id.as_str());
                if id == ctx.app_id {
                    // Asked for itself: it is on the screen already.
                } else if !installed {
                    eprintln!("gizlet: not handing the screen to {id}: it is not installed");
                } else if !backend.allowed(ctx, &id) {
                    eprintln!("gizlet: not handing the screen to {id}: it is not allowed in this profile");
                } else if backend.handoff(Target::App { id: id.clone(), args: Vec::new() }, Some(ctx.as_target())).is_ok() {
                    println!("gizlet: {} hands the screen to {id}, as asked", ctx.app_id);
                }
            }
        }
        // Whoever asked for the next program: say so, and end the app if it does not quit in time.
        if ending_at.is_none() && shared.notify_handoff() {
            // The deadline before the telling: no client can put it off.
            ending_at = Some(now + crate::handoff::HANDOFF_GRACE);
        }
        if let (Some(at), false) = (ending_at, ended) {
            if now >= at {
                ended = true;
                ender();
            }
        }
        if status_events && shared.has_clients() {
            if now.duration_since(status_at) >= STATUS_EVERY {
                status_at = now;
                let status = backend.status();
                if last_status.as_ref() != Some(&status) {
                    if last_status.is_some() {
                        shared.broadcast("status.changed", status.clone());
                    }
                    last_status = Some(status);
                }
            }
            let active = last_downloads.as_ref().is_some_and(|jobs| !jobs.is_empty());
            let every = if active { DOWNLOADS_ACTIVE_EVERY } else { STATUS_EVERY };
            if now.duration_since(downloads_at) >= every {
                downloads_at = now;
                let jobs = backend.downloads();
                if last_downloads.as_ref() != Some(&jobs) {
                    if last_downloads.is_some() {
                        shared.broadcast("downloads.changed", json!({ "jobs": jobs }));
                    }
                    last_downloads = Some(jobs);
                }
            }
            if !ctx.kids {
                if let Some(session) = backend.now_playing_changed() {
                    shared.broadcast("now_playing.changed", json!({ "session": session }));
                }
            }
        }
        let (lock, cvar) = &shared.stop_wait;
        let stopped = lock.lock().unwrap_or_else(|e| e.into_inner());
        let _ = cvar.wait_timeout_while(stopped, TICK, |s| !*s);
    }
}

/// The app ID in `/run/gizlet-launch`, taken.
fn take_request(paths: &crate::handoff::Paths) -> Option<String> {
    let text = fs::read_to_string(&paths.request).ok()?;
    let _ = fs::remove_file(&paths.request);
    text.lines().next().map(str::trim).filter(|id| gizlet_base::names::is_valid_id(id)).map(str::to_string)
}

impl Ctx {
    pub fn has(&self, permission: Permission) -> bool {
        self.effective.contains(&permission)
    }
}

/// How many of `gizlet host ARGS` are its own: those before `--`. What follows is an app's
/// arguments, passed on as they are, `--json` included.
fn own_args(args: &[String]) -> usize {
    args.iter().position(|a| a == "--").unwrap_or(args.len())
}

/// Whether `gizlet host ARGS` prints JSON alone: `--json` among its own arguments.
fn json_only(args: &[String]) -> bool {
    args[..own_args(args)].iter().any(|a| a == "--json")
}

/// What `gizlet host ARGS` asks: a method and its params.
pub fn parse_command(args: &[String]) -> Result<(&'static str, Value), String> {
    let (own, forwarded) = args.split_at(own_args(args));
    let words: Vec<&str> = own.iter().map(String::as_str).filter(|w| *w != "--json").chain(forwarded.iter().map(String::as_str)).collect();
    let number = |w: &str| w.parse::<u64>().map_err(|_| format!("{w} is not a number"));
    Ok(match words.as_slice() {
        ["hello"] => ("hello", Value::Null),
        ["apps"] => ("apps.list", json!({})),
        ["apps", "--services"] => ("apps.list", json!({ "include_services": true })),
        ["app", id] => ("apps.get", json!({ "id": id })),
        ["launch", id] if *id != "--no-return" => ("apps.launch", json!({ "id": id })),
        ["launch", id, "--no-return"] | ["launch", "--no-return", id] if *id != "--no-return" => {
            ("apps.launch", json!({ "id": id, "return": false }))
        }
        ["launch", id, "--", args @ ..] if *id != "--no-return" => ("apps.launch", json!({ "id": id, "args": args })),
        ["launch", id, "--no-return", "--", args @ ..] | ["launch", "--no-return", id, "--", args @ ..] if *id != "--no-return" => {
            ("apps.launch", json!({ "id": id, "args": args, "return": false }))
        }
        ["resume", id] if *id != "--no-return" => ("apps.resume", json!({ "id": id })),
        ["resume", id, "--no-return"] | ["resume", "--no-return", id] if *id != "--no-return" => {
            ("apps.resume", json!({ "id": id, "return": false }))
        }
        ["status"] => ("status.get", json!({})),
        ["downloads"] => ("downloads.list", json!({})),
        ["open", target] if *target != "--no-return" => ("system.open", json!({ "target": target })),
        ["open", target, "--no-return"] | ["open", "--no-return", target] if *target != "--no-return" => {
            ("system.open", json!({ "target": target, "return": false }))
        }
        ["volume", "set", n] => ("device.set_volume", json!({ "percent": number(n)? })),
        ["volume", "mute", on @ ("on" | "off")] => ("device.set_muted", json!({ "muted": *on == "on" })),
        ["brightness", "set", n] => ("device.set_brightness", json!({ "percent": number(n)? })),
        ["media", id, command] => ("media.command", json!({ "id": id, "command": command })),
        ["media", id, command, arg] => {
            let arg: Value = arg.parse::<u64>().map(Value::from).or_else(|_| arg.parse::<f64>().map(Value::from)).map_err(|_| format!("{arg} is not a number"))?;
            ("media.command", json!({ "id": id, "command": command, "arg": arg }))
        }
        ["media-vol", id, n] => ("media.set_volume", json!({ "id": id, "percent": number(n)? })),
        ["download-cancel", id] => ("downloads.cancel", json!({ "id": id })),
        ["sleep"] => ("power.sleep", json!({})),
        ["fs", "volumes"] => ("fs.external.volumes", json!({})),
        ["fs", "eject", volume, token] => ("fs.external.eject", json!({ "volume": volume, "token": token })),
        ["fs", op @ ("ls" | "stat" | "mkdir"), volume, path] => (
            match *op {
                "ls" => "fs.external.ls",
                "stat" => "fs.external.stat",
                _ => "fs.external.mkdir",
            },
            json!({ "volume": volume, "path": path }),
        ),
        ["fs", op @ ("copy" | "move"), volume, from, to, rest @ ..] if !volume.starts_with("--") => {
            let mut to_volume: Option<&str> = None;
            let mut overwrite = false;
            let mut it = rest.iter();
            while let Some(&flag) = it.next() {
                match flag {
                    "--overwrite" if !overwrite => overwrite = true,
                    "--to-volume" if to_volume.is_none() => {
                        let v = it.next().ok_or_else(|| USAGE.to_string())?;
                        if v.starts_with("--") {
                            return Err(USAGE.into());
                        }
                        to_volume = Some(*v);
                    }
                    _ => return Err(USAGE.into()),
                }
            }
            let mut map = Map::new();
            map.insert("volume".into(), json!(volume));
            if let Some(dst) = to_volume {
                map.insert("to_volume".into(), json!(dst));
            }
            map.insert("from".into(), json!(from));
            map.insert("to".into(), json!(to));
            map.insert("overwrite".into(), json!(overwrite));
            (if *op == "copy" { "fs.external.copy" } else { "fs.external.move" }, Value::Object(map))
        }
        ["fs", "rm", volume, path, rest @ ..] if rest.is_empty() || rest == ["--recursive"] => {
            ("fs.external.rm", json!({ "volume": volume, "path": path, "recursive": !rest.is_empty() }))
        }
        ["saves", "list"] => ("saves.list", json!({})),
        ["saves", "export", id, dest] => ("saves.export", json!({ "app_id": id, "dest_in_home": dest })),
        ["saves", "import", id, src] => ("saves.import", json!({ "app_id": id, "src_in_home": src })),
        ["saves", "clear", id] => ("saves.clear", json!({ "app_id": id })),
        ["pkg", "storage"] => ("packages.storage", json!({})),
        ["pkg", "install", path] => ("packages.install_local", json!({ "source": "home", "path": path })),
        ["pkg", "install", path, "--external", volume] => ("packages.install_local", json!({ "source": "external", "volume": volume, "path": path })),
        ["pkg", "uninstall", id] => ("packages.uninstall", json!({ "id": id })),
        ["assets", "volumes"] => ("assets.volumes", json!({})),
        ["assets", "refresh-index", rest @ ..] => {
            let mut map = Map::new();
            let mut it = rest.iter();
            while let Some(&flag) = it.next() {
                match flag {
                    "--volume" => {
                        let v = it.next().ok_or_else(|| USAGE.to_string())?;
                        map.insert("volume".into(), json!(v));
                    }
                    "--mode" => {
                        let m = it.next().ok_or_else(|| USAGE.to_string())?;
                        map.insert("mode".into(), json!(m));
                    }
                    "--cursor" => {
                        let n: u64 = it.next().ok_or_else(|| USAGE.to_string())?.parse().map_err(|_| USAGE.to_string())?;
                        map.insert("cursor".into(), json!(n));
                    }
                    "--limit" => {
                        let n: u64 = it.next().ok_or_else(|| USAGE.to_string())?.parse().map_err(|_| USAGE.to_string())?;
                        map.insert("limit".into(), json!(n));
                    }
                    _ => return Err(USAGE.into()),
                }
            }
            ("assets.refresh_index", Value::Object(map))
        }
        ["assets", "scan", rules_path, rest @ ..] => {
            let mut map = Map::new();
            map.insert("rules_path".into(), json!(rules_path));
            let mut it = rest.iter();
            while let Some(&flag) = it.next() {
                match flag {
                    "--volume" => {
                        let v = it.next().ok_or_else(|| USAGE.to_string())?;
                        map.insert("volume".into(), json!(v));
                    }
                    "--mode" => {
                        let m = it.next().ok_or_else(|| USAGE.to_string())?;
                        map.insert("mode".into(), json!(m));
                    }
                    "--cursor" => {
                        let n: u64 = it.next().ok_or_else(|| USAGE.to_string())?.parse().map_err(|_| USAGE.to_string())?;
                        map.insert("cursor".into(), json!(n));
                    }
                    "--limit" => {
                        let n: u64 = it.next().ok_or_else(|| USAGE.to_string())?.parse().map_err(|_| USAGE.to_string())?;
                        map.insert("limit".into(), json!(n));
                    }
                    _ => return Err(USAGE.into()),
                }
            }
            ("assets.scan", Value::Object(map))
        }
        ["store", "install", rest @ ..] => {
            let mut repos: Vec<&str> = Vec::new();
            let mut channel: Option<&str> = None;
            let mut it = rest.iter();
            while let Some(&tok) = it.next() {
                if tok == "--channel" {
                    let ch = it.next().ok_or_else(|| USAGE.to_string())?;
                    channel = Some(*ch);
                } else if tok.starts_with("--") {
                    return Err(USAGE.into());
                } else {
                    repos.push(tok);
                }
            }
            if repos.is_empty() {
                return Err(USAGE.into());
            }
            let mut map = Map::new();
            map.insert("repos".into(), json!(repos));
            if let Some(ch) = channel {
                map.insert("channel".into(), json!(ch));
            }
            ("store.install", Value::Object(map))
        }
        _ => return Err(USAGE.into()),
    })
}

pub const USAGE: &str = "\
usage: gizlet host COMMAND [--json]   (for apps the profile granted permissions)
  hello | apps [--services] | app ID | launch ID [--no-return] [-- ARGS] | resume ID [--no-return]
  status | downloads | open TARGET [--no-return]
  volume set N | volume mute on|off | brightness set N | sleep
  media ID play|pause|next|previous|stop | media ID seek SECONDS | media ID skipto N
  media-vol ID N | download-cancel ID
  fs volumes | fs eject VOLUME TOKEN | fs ls|stat|mkdir VOLUME PATH
  fs copy|move VOLUME FROM TO [--to-volume VOLUME] [--overwrite] | fs rm VOLUME PATH [--recursive]
  saves list | saves export ID DEST | saves import ID SRC | saves clear ID
  pkg storage | pkg install PATH [--external VOLUME] | pkg uninstall ID
  assets volumes | assets refresh-index [--volume KEY] [--mode fast|deep]
  assets scan RULES_PATH [--volume KEY] [--mode fast|deep] [--cursor N] [--limit N]
  store install [--channel stable|dev] REPO...
  mock --socket PATH [--apps FILE] [--kids] [--mode launcher|preview|app] [--grant all|LIST]
       [--decline | --lock-out | --defer] [--volume DIR] [--home DIR] [--app-dir DIR]
       (on a computer: serve the protocol with made-up data)";

/// Prints the answer as JSON and gives the exit status: 0, 77 when refused, 2 for wrong params.
pub fn print_answer(result: Result<Value, Error>, json_only: bool) -> i32 {
    match result {
        Ok(value) => {
            let text = if json_only { serde_json::to_string(&value) } else { serde_json::to_string_pretty(&value) };
            println!("{}", text.unwrap_or_default());
            0
        }
        Err(error) => {
            if json_only {
                println!("{}", json!({ "error": error.to_json() }));
            }
            eprintln!("gizlet host: {} ({})", error.message, error.code);
            match error.code {
                code::PERMISSION_DENIED | code::KIDS_MODE_BLOCKED => crate::broker::REFUSED,
                code::INVALID_PARAMS => 2,
                _ => 1,
            }
        }
    }
}

/// A fresh privileged command has no access to the session's live mount
/// worker. Send these two commands as the app UID to the same authenticated
/// socket the desktop uses directly. The server checks uid and permissions.
pub fn desktop_storage(args: &[String]) -> Option<i32> {
    if std::env::var(gizlet_base::names::DESKTOP_GUARD_ENV).as_deref() != Ok("1") {
        return None;
    }
    let (method, params) = parse_command(args).ok()?;
    if !matches!(method, "fs.external.volumes" | "fs.external.eject") {
        return None;
    }
    let result = std::env::var_os(HOST_SOCK_ENV)
        .ok_or_else(|| Error::denied(Permission::FsExternal))
        .and_then(|path| UnixStream::connect(path).map_err(|e| Error::io(e.to_string())))
        .and_then(|stream| request_storage(stream, method, params));
    Some(print_answer(result, json_only(args)))
}

fn request_storage(mut stream: UnixStream, method: &str, params: Value) -> Result<Value, Error> {
    let io_error = |e: io::Error| Error::io(e.to_string());
    let timeout = Duration::from_secs(20);
    stream.set_write_timeout(Some(WRITE_TIMEOUT)).map_err(io_error)?;
    stream.set_read_timeout(Some(timeout)).map_err(io_error)?;
    writeln!(stream, "{}", json!({ "id": 1, "method": method, "params": params })).map_err(io_error)?;
    let deadline = Instant::now() + timeout;
    let mut reader = BufReader::new(stream);
    let mut line = Vec::new();
    while Instant::now() < deadline {
        // macOS can reject a new timeout once the peer has closed. The
        // original timeout remains set and a reply may still be buffered.
        let _ = reader.get_ref().set_read_timeout(Some(deadline.saturating_duration_since(Instant::now())));
        line.clear();
        let len = (&mut reader).take(LINE_MAX as u64 + 1).read_until(b'\n', &mut line).map_err(io_error)?;
        if len == 0 || len > LINE_MAX { break; }
        let reply: Value = serde_json::from_slice(&line).map_err(|e| Error::io(e.to_string()))?;
        if reply["id"] != 1 { continue; } // hello or an event
        if reply["ok"] == true { return Ok(reply["result"].clone()); }
        let msg = reply["error"]["message"].as_str().unwrap_or("storage request failed");
        return Err(match reply["error"]["code"].as_str() {
            Some(code::PERMISSION_DENIED) => Error::denied(Permission::FsExternal),
            Some(code::KIDS_MODE_BLOCKED) => Error::kids(msg),
            Some(code::BUSY) => Error::new(code::BUSY, msg),
            Some(code::NOT_FOUND) => Error::not_found(msg),
            _ => Error::io(msg),
        });
    }
    Err(Error::io("missing storage response"))
}

/// `gizlet host ARGS` on the root side, run by the broker for the app in `GIZLET_BROKERED_FOR`.
pub fn command(args: &[String]) -> i32 {
    if args.first().map(String::as_str) == Some("mock") {
        return mock::command(&args[1..]);
    }
    let json_only = json_only(args);
    let (method, params) = match parse_command(args) {
        Ok(parsed) => parsed,
        Err(usage) => {
            eprintln!("{usage}");
            return 2;
        }
    };
    let Some(app) = std::env::var(gizlet_base::names::FOR_ENV).ok().filter(|id| gizlet_base::names::is_valid_id(id)) else {
        eprintln!("gizlet host: for apps, which reach it through the Launcher's gizlet; on a computer, try gizlet host mock");
        return crate::broker::REFUSED;
    };
    if !gizlet_base::users::is_root() {
        eprintln!("gizlet host: needs the root side");
        return crate::broker::REFUSED;
    }
    let mode = std::env::var(MODE_ENV).ok().and_then(|m| Mode::parse(&m)).unwrap_or(Mode::App);
    let lang = std::env::var("GIZLET_LANG").unwrap_or_else(|_| "en".into());
    let library = gizlet_packages::apps::Library::open();
    let mut ctx = match library.get(&app).and_then(|package| Ctx::resolve(library.prefix(), &package.manifest, mode, &lang)) {
        Ok(ctx) => ctx,
        Err(error) => {
            eprintln!("gizlet host: {error}");
            return 1;
        }
    };
    if let Some(path) = std::env::var_os(ARGS_FILE_ENV) {
        if let Ok(bytes) = fs::read(path) {
            if let Ok(parsed) = serde_json::from_slice::<Vec<String>>(&bytes) {
                ctx.args = parsed;
            }
        }
    }
    let backend = device::Device::new(library.prefix().to_path_buf(), crate::handoff::Paths::system());
    print_answer(call(&ctx, &backend, method, &params), json_only)
}

#[cfg(test)]
mod tests;
